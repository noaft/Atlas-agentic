use super::{
    checkpoint::{Checkpoint, Node},
    items, CompactionDepth, EventCompactionPolicy, Frontier, Item,
};
use crate::{
    agents::{Agent, AgentRequest},
    conversations::{CompactionProgress, ConversationMessage},
    models::RetryPolicy,
    runtime::context::ContextPreparationRequest,
    sessions::SessionJournal,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

pub(crate) struct Operation<'a> {
    pub journal: &'a SessionJournal,
    pub agent: &'a dyn Agent,
    pub request: ContextPreparationRequest<'a>,
    pub turn: Option<&'a str>,
    pub native_envelope: bool,
    pub depth: CompactionDepth,
    pub policy: &'a EventCompactionPolicy,
    pub retry: &'a RetryPolicy,
    pub interrupted: &'a dyn Fn() -> bool,
    pub progress: &'a mut dyn FnMut(CompactionProgress),
}
#[derive(Default)]
pub(crate) struct TurnCompactionState {
    cache: super::cache::SourceCache,
    failed: Option<String>,
    count_retry: Option<CountRetry>,
    pending: Option<(Checkpoint, Value, String, String)>,
}
// A count can fail before admission. Keep this phase inside the planner so
// its retry still applies checkpoint recovery, safety margins and auto policy.
struct CountRetry {
    key: String,
    phase: CountPhase,
}
enum CountPhase {
    Initial,
    Fallback { hard: u64, reason: String },
}

impl TurnCompactionState {
    pub(crate) fn accept(&mut self, journal: &SessionJournal, turn: &str) -> Result<(), String> {
        if let Some((cp, finish, _, owner)) = self.pending.take() {
            // Before first acceptance both appends remain staged. response_accepted
            // then publishes the checkpoint, completed operation and chat together.
            let seq = journal.metadata()?.last_sequence;
            journal
                .record_if_current(
                    seq,
                    &owner,
                    turn,
                    "compaction_checkpoint",
                    serde_json::to_value(cp).map_err(|_| "Invalid staged checkpoint")?,
                )?
                .ok_or("Session changed before staged acceptance")?;
            journal.record(turn, "compaction_finished", finish)?;
        }
        Ok(())
    }
}
#[derive(Clone)]
pub(crate) struct Selection {
    pub history: Vec<ConversationMessage>,
    pub history_ids: Vec<String>,
    pub input: String,
    pub manifest: Vec<Value>,
    pub frontier: Frontier,
    pub tokens: Option<u64>,
    pub max_output: Option<u64>,
    pub estimated: bool,
    pub message: String,
}
impl Operation<'_> {
    fn selection(
        &self,
        src: &[Item],
        frontier: Frontier,
        output: Option<u64>,
        interrupted: &dyn Fn() -> bool,
    ) -> Result<Selection, String> {
        let (history, history_ids) = frontier.render(src, self.turn);
        let (input, mut manifest) = if self.native_envelope {
            super::live::render(self.request.input, self.turn, src, &frontier)?
        } else {
            (self.request.input.to_owned(), vec![])
        };
        if self.turn.is_some() {
            let raw: HashSet<_> = history_ids.iter().collect();
            for i in src.iter().filter(|i| {
                raw.contains(&i.id)
                    && matches!(
                        i.kind.as_str(),
                        "context_evidence" | "tool_call" | "tool_result"
                    )
            }) {
                if let Some(hash) = &i.expected_hash {
                    manifest.push(json!({"itemId":i.id,"sha256":hash,"mode":"historical","eventSequence":i.sequence,"field":i.part}));
                }
            }
        }
        let mut selected = Selection {
            history,
            history_ids,
            input,
            manifest,
            frontier,
            tokens: None,
            max_output: output,
            estimated: false,
            message: String::new(),
        };
        let estimate = self.agent.estimate_request_with_control(
            &AgentRequest {
                input: &selected.input,
                history: &selected.history,
                memory_blocks: &[],
                tools: self.request.tools,
                activity_context: None,
                images: self.request.images,
                max_output_tokens: output,
            },
            interrupted,
        )?;
        selected.tokens = estimate.map(|e| e.tokens);
        selected.estimated = estimate.is_some_and(|e| e.estimated);
        Ok(selected)
    }
    // Only failed counts need a key. Include the native envelope provenance,
    // caller's catalogue and actual image bytes without retaining extra images.
    pub(super) fn count_key(&self, authority: &str) -> String {
        super::digest(&(
            authority,
            self.turn,
            self.native_envelope,
            self.request.input,
            self.request
                .tools
                .iter()
                .map(|t| (&t.name, &t.description, &t.input_schema))
                .collect::<Vec<_>>(),
            self.request
                .images
                .iter()
                .map(|i| {
                    (
                        &i.mime_type,
                        i.width,
                        i.height,
                        i.detail,
                        super::bytes_digest(&i.bytes),
                    )
                })
                .collect::<Vec<_>>(),
            self.agent.model_name(),
            self.depth,
            self.policy,
        ))
    }
    fn count_for_admission(
        &self,
        cache: &super::cache::SourceCache,
        frontier: Frontier,
        output: Option<u64>,
        retry: &mut Option<CountRetry>,
        phase: CountPhase,
        authority: &str,
    ) -> Result<Selection, String> {
        self.selection(&cache.items, frontier, output, self.interrupted)
            .inspect_err(|error| {
                if self.turn.is_some() && self.agent.is_retryable_error(error) {
                    *retry = Some(CountRetry {
                        key: self.count_key(authority),
                        phase,
                    });
                }
            })
    }
}
fn job<'a>(
    src: &'a [Item],
    roots: &'a [Node],
    active: Option<&str>,
    skipped: &HashSet<String>,
) -> Option<(&'a [Item], Vec<&'a Node>)> {
    let indices: std::collections::HashMap<_, _> =
        src.iter().enumerate().map(|(i, s)| (&s.id, i)).collect();
    let positions = |n: &Node| {
        n.source_item_ids
            .first()
            .and_then(|id| indices.get(id))
            .copied()
    };
    for three in roots.windows(3) {
        if three.iter().any(|n| n.summary.record_context.is_some()) {
            continue;
        }
        let (Some(a), Some(b), Some(c)) = (
            positions(&three[0]),
            positions(&three[1]),
            positions(&three[2]),
        ) else {
            continue;
        };
        if !skipped.contains(&three[0].id)
            && three.iter().all(|n| n.level == three[0].level)
            && a + three[0].source_item_ids.len() == b
            && b + three[1].source_item_ids.len() == c
        {
            let span = &src[a..c + three[2].source_item_ids.len()];
            if !span.iter().any(|i| i.pinned || i.owner != span[0].owner)
                && span.iter().all(|i| {
                    (Some(i.turn.as_str()) == active) == (Some(span[0].turn.as_str()) == active)
                })
            {
                return Some((span, three.iter().collect()));
            }
        }
    }
    let covered: HashSet<_> = roots
        .iter()
        .flat_map(|n| n.source_item_ids.iter())
        .collect();
    let eligible = |i: &Item| {
        !i.pinned
            && !skipped.contains(&i.id)
            && !covered.contains(&i.id)
            && (Some(i.turn.as_str()) != active
                || matches!(
                    i.kind.as_str(),
                    "context_evidence" | "tool_call" | "tool_result"
                ))
    };
    let mut start = 0;
    while start < src.len() {
        let i = &src[start];
        if !eligible(i) {
            start += 1;
            continue;
        }
        let mut end = start;
        while let Some(j) = src.get(end) {
            if !eligible(j)
                || i.owner != j.owner
                || (Some(i.turn.as_str()) == active) != (Some(j.turn.as_str()) == active)
            {
                break;
            }
            end += 1;
        }
        let span = &src[start..end];
        // Gather consecutive eligible history across turn boundaries. The record
        // generator packs this span using the provider's actual token estimate.
        if Some(i.turn.as_str()) != active || span.iter().any(|i| i.kind == "context_evidence") {
            return Some((span, vec![]));
        }
        start = end;
    }
    None
}

// Group only adjacent record coverage, never crossing raw input, pins or steering.
fn record_job<'a>(
    src: &'a [Item],
    roots: &'a [Node],
    skipped: &HashSet<String>,
    active: Option<&str>,
) -> Option<(&'a [Item], Vec<&'a Node>)> {
    let mut group = vec![];
    let mut start = 0;
    let mut end = 0;
    for node in roots {
        let Some(pos) = src
            .iter()
            .position(|i| node.source_item_ids.first() == Some(&i.id))
        else {
            continue;
        };
        let next = pos + node.source_item_ids.len();
        let eligible = node
            .summary
            .record_context
            .as_ref()
            .is_some_and(|c| c.records.iter().any(|r| !skipped.contains(&r.id)))
            && !src[pos..next]
                .iter()
                .any(|i| i.pinned || i.owner != src[pos].owner)
            && (group.is_empty()
                || (src[pos].owner == src[start].owner
                    && (Some(src[pos].turn.as_str()) == active)
                        == (Some(src[start].turn.as_str()) == active)));
        if !eligible || (!group.is_empty() && pos != end) {
            if !group.is_empty() {
                break;
            }
            continue;
        }
        if group.is_empty() {
            start = pos;
        }
        end = next;
        group.push(node);
    }
    (!group.is_empty()).then(|| (&src[start..end], group))
}

pub(crate) fn operate(
    op: &mut Operation<'_>,
    state: &mut TurnCompactionState,
) -> Result<Selection, String> {
    let cache = op.journal.compaction_drafts().clone();
    let id = op.journal.id();
    let (lease, mut draft) = cache.take(&id)?;
    if op.agent.model_source().is_none()
        || draft
            .as_ref()
            .is_some_and(|d| !d.matches_request(op).unwrap_or(false))
    {
        draft = None;
    }
    let result = operate_inner(op, state, &mut draft);
    if let (Ok(selection), Some(pending)) = (&result, &mut draft) {
        // Only rebase onto a verified prefix generated by this same operation.
        // Other frontier/source changes still invalidate the receipt cache.
        if pending
            .rebase_published_prefix(op, &selection.frontier)
            .is_err()
        {
            draft = None;
        }
    }
    if (op.interrupted)() || op.agent.model_source().is_none() {
        draft = None;
    }
    cache.finish(&id, lease, draft)?;
    result
}
fn operate_inner(
    op: &mut Operation<'_>,
    state: &mut TurnCompactionState,
    draft: &mut Option<super::generation::GenerationDraft>,
) -> Result<Selection, String> {
    let p = op.policy;
    p.validate()?;
    if (op.interrupted)() {
        return Err("Compaction interrupted".into());
    }
    let authority = op.journal.metadata()?.authority_fingerprint();
    if let Some(retry) = &state.count_retry {
        // A native steering admission starts a fresh epoch even if its literal
        // input happens to equal the previous one. Worker events alone do not.
        let new_epoch = retry.key != op.count_key(&authority)
            || op.journal.with_events(|events| {
                Ok(events
                    .get(state.cache.events.len()..)
                    .ok_or("Session prefix changed")?
                    .iter()
                    .any(|e| e.kind == "user_input_accepted"))
            })?;
        if new_epoch {
            state.count_retry = None;
        }
    }
    if !matches!(
        state.count_retry.as_ref().map(|r| &r.phase),
        Some(CountPhase::Initial)
    ) {
        state.cache.refresh(op.journal, op.turn, p)?;
    }
    let readback = op
        .request
        .tools
        .iter()
        .any(|t| t.name == "read_session_events");
    if !readback {
        for item in &mut state.cache.items {
            item.pinned |= item
                .selection
                .as_ref()
                .is_some_and(|s| s["truncated"] == true);
        }
    }
    let events = &state.cache.events;
    let src = state.cache.items.as_slice();
    let base = state.cache.frontier.clone();
    let limits = op.agent.model_limits()?;
    if let Some(l) = limits {
        l.validate()?
    }
    let (independent_input, independent_output) = op.agent.independent_token_limits()?;
    let combined = limits.map(|l| l.context_window);
    let output = limits
        .map(|l| l.max_output_tokens)
        .into_iter()
        .chain(independent_output)
        .min();
    let reserve = output.map(|max| {
        op.agent
            .memory_policy()
            .cloned()
            .unwrap_or_default()
            .output_reserve_tokens
            .min(max)
    });
    let manual = op.turn.is_none();
    let input_limit = combined
        .map(|c| c.saturating_sub(reserve.unwrap_or_default()))
        .into_iter()
        .chain(independent_input)
        .min();
    let hard_limit = input_limit.map(|b| {
        b.saturating_sub(p.safety_margin_tokens)
            .saturating_sub(if manual {
                p.next_input_reserve_tokens
            } else {
                0
            })
    });
    if let Some(CountRetry {
        phase: CountPhase::Fallback { hard, reason },
        ..
    }) = state.count_retry.take()
    {
        // A failed automatic operation may use its prior frontier only after
        // a positive, current fit. Never re-enter the unknown-capacity fast path.
        let hard = hard_limit.map_or(0, |limit| limit.min(hard));
        return checked_fallback(op, state, hard, reserve, reason, &authority);
    }
    if let Some((cp, finish, signature, owner)) = state.pending.take() {
        if owner != authority {
            return Err("Native session authority changed during compaction".into());
        }
        let mut frontier = base.clone();
        let prefix = items(&events[..cp.source_high_watermark as usize], op.turn, p)?;
        if !events
            .iter()
            .skip(cp.source_high_watermark as usize)
            .any(|e| e.kind == "user_input_accepted")
            && frontier.apply(&cp, &prefix, false).is_ok()
        {
            let next = match op.count_for_admission(
                &state.cache,
                frontier,
                reserve,
                &mut state.count_retry,
                CountPhase::Initial,
                &authority,
            ) {
                Ok(next) => next,
                Err(error) => {
                    state.pending = Some((cp, finish, signature, owner));
                    return Err(error);
                }
            };
            if next
                .tokens
                .zip(hard_limit)
                .is_some_and(|(n, hard)| n < hard)
            {
                state.pending = Some((cp, finish, signature, owner));
                return Ok(next);
            }
        }
        let mut cancelled = finish;
        cancelled["status"] = json!("superseded");
        op.journal.record(
            op.turn.ok_or("Missing staged owner")?,
            "compaction_finished",
            cancelled,
        )?;
        state.failed = Some(signature);
    }
    let mut initial = op.count_for_admission(
        &state.cache,
        base.clone(),
        reserve,
        &mut state.count_retry,
        CountPhase::Initial,
        &authority,
    )?;
    initial.message = base.view.warnings.join("; ");
    let Some((hard, count)) = hard_limit.zip(initial.tokens) else {
        if !base.view.warnings.is_empty() {
            return Err("Invalid checkpoint: cannot verify fallback context budget".into());
        }
        if manual {
            return Err("Model capacity unknown or token accounting unavailable; configure limits before compacting".into());
        }
        return Ok(initial);
    };
    let target = hard.saturating_mul(p.target_percent) / 100;
    let pressure = count >= hard.saturating_mul(p.trigger_percent) / 100;
    let signature = if !manual && p.auto_enabled && pressure {
        super::digest(&(
            src.iter()
                .filter(|i| !i.pinned)
                .map(Item::fingerprint)
                .collect::<Vec<_>>(),
            &base.view.checkpoint_id,
            op.agent.model_name(),
            hard,
            p.target_percent,
        ))
    } else {
        String::new()
    };
    let compact_pressure = if manual
        && base
            .view
            .roots
            .iter()
            .any(|n| n.summary.record_context.is_some())
    {
        let content = json!(base
            .view
            .roots
            .iter()
            .filter(|n| n.summary.record_context.is_some())
            .map(|n| n.summary.visible())
            .collect::<Vec<_>>())
        .to_string();
        op.agent
            .estimate_summary_with_control(
                &crate::models::SummaryRequest {
                    system_prompt: "",
                    content: &content,
                    max_output_tokens: p
                        .merge_output_tokens
                        .min(output.unwrap_or(p.merge_output_tokens)),
                },
                op.interrupted,
            )?
            .is_some_and(|e| e.tokens > hard.saturating_mul(p.compact_budget_percent) / 100)
    } else {
        false
    };
    let run = if manual {
        op.depth == CompactionDepth::Deep || count > target || compact_pressure
    } else {
        p.auto_enabled && pressure && state.failed.as_ref() != Some(&signature)
    };
    if !run {
        if count >= hard {
            return Err(
                "Request exceeds model context; reduce protected input or choose a larger model"
                    .into(),
            );
        }
        if initial.message.is_empty() {
            initial.message = if manual {
                "Context is already below target"
            } else {
                "Context checked before inference"
            }
            .into()
        }
        return Ok(initial);
    }
    if !src
        .iter()
        .any(|i| i.mask_for_compact && !base.masked_reasoning_ids.contains(&i.id))
        && job(src, &base.view.roots, op.turn, &HashSet::new()).is_none()
        && (!compact_pressure
            || record_job(src, &base.view.roots, &HashSet::new(), op.turn).is_none())
    {
        if count >= hard {
            return Err("Request exceeds model context; protected input and pending work cannot be compacted".into());
        }
        initial.message = "No eligible evidence; protected context retained".into();
        return Ok(initial);
    }
    let id = uuid::Uuid::new_v4().to_string();
    let owner = op.turn.unwrap_or(&id);
    let trigger = if manual { "manual" } else { "automatic" };
    let _maintenance_trace =
        manual.then(|| crate::diagnostics::session_trace(&op.journal.id().to_string(), &id));
    let high = events.last().map_or(0, |e| e.sequence);
    let mut cp = base.checkpoint(src, vec![], high, &id, trigger, count);
    cp.policy = p.clone();
    cp.thinking_mask_version = p.mask_thinking_on_compact.then_some(1);
    op.journal.record(
        owner,
        "compaction_started",
        json!({"operationId":id,"trigger":trigger,"inputBefore":count}),
    )?;
    let deadline = Instant::now() + Duration::from_secs(p.operation_deadline_seconds);
    let stop = || (op.interrupted)() || Instant::now() >= deadline;
    let mut usage = vec![];
    let result = (|| {
        let mut current = base.clone();
        let mut after = count;
        cp.masked_reasoning_ids = src
            .iter()
            .filter(|i| i.mask_for_compact && !current.masked_reasoning_ids.contains(&i.id))
            .map(|i| i.id.clone())
            .collect();
        if !cp.masked_reasoning_ids.is_empty() {
            cp.schema_version = 2;
            current
                .masked_reasoning_ids
                .extend(cp.masked_reasoning_ids.iter().cloned());
            after = op
                .selection(src, current.clone(), reserve, &stop)?
                .tokens
                .ok_or("Lost token accounting while masking thinking")?;
        }
        cp.root_node_ids = current.view.roots.iter().map(|n| n.id.clone()).collect();
        let mut skipped = HashSet::new();
        let mut jobs_used = 0;
        let mut selection_round = 0;
        let mut selected_nodes = HashSet::new();
        let compact_budget = hard.saturating_mul(p.compact_budget_percent) / 100;
        for k in 0..p.max_summary_jobs {
            if stop() {
                return Err("Compaction interrupted or deadline reached".into());
            }
            if jobs_used >= p.max_summary_jobs {
                break;
            }
            let compact_payload = json!(current
                .view
                .roots
                .iter()
                .filter(|n| n.summary.record_context.is_some())
                .map(|n| n.summary.visible())
                .collect::<Vec<_>>());
            let max = p
                .merge_output_tokens
                .min(output.ok_or("Summary output capacity unknown")?);
            let summary_input = combined
                .map(|c| c.saturating_sub(max))
                .into_iter()
                .chain(independent_input)
                .min()
                .ok_or("Summary input capacity unknown")?;
            let probe = super::record_ops::Calls {
                op,
                usage: &mut usage,
                used: &mut jobs_used,
                stop: &stop,
                max,
                input_budget: summary_input,
                failed_after_prefix: false,
                draft,
            };
            let compact_tokens = if compact_payload.as_array().is_some_and(|a| a.is_empty()) {
                0
            } else {
                probe.count("", &compact_payload)?
            };
            let needs_cleanup =
                compact_tokens > compact_budget && selection_round < p.selection_rounds;
            if (k > 0 || !cp.masked_reasoning_ids.is_empty())
                && after <= target
                && op.depth == CompactionDepth::Normal
                && !needs_cleanup
            {
                break;
            }
            let wanted = compact_tokens
                .saturating_sub(compact_budget.saturating_mul(p.headroom_percent) / 100)
                .saturating_mul(p.packing_factor);
            let cleanup = if needs_cleanup {
                if let Some((span, group)) =
                    record_job(src, &current.view.roots, &selected_nodes, op.turn)
                {
                    let mut lo = 1;
                    let mut hi = group.len();
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        let payload = json!(group[..mid]
                            .iter()
                            .map(|n| n.summary.visible())
                            .collect::<Vec<_>>());
                        if probe.count("", &payload)? >= wanted {
                            hi = mid;
                        } else {
                            lo = mid + 1;
                        }
                    }
                    let length = group[..lo]
                        .iter()
                        .map(|n| n.source_item_ids.len())
                        .sum::<usize>();
                    Some((&span[..length], group[..lo].to_vec()))
                } else {
                    None
                }
            } else {
                None
            };
            let selecting = cleanup.is_some();
            let Some((span, children)) =
                cleanup.or_else(|| job(src, &current.view.roots, op.turn, &skipped))
            else {
                break;
            };
            (op.progress)(CompactionProgress {
                completed_blocks: k,
                total_blocks: p.max_summary_jobs,
            });
            let max = if selecting || !children.is_empty() {
                p.merge_output_tokens
            } else {
                p.leaf_output_tokens
            }
            .min(output.ok_or("Summary output capacity unknown")?);
            let summary_input = combined
                .map(|c| c.saturating_sub(max))
                .into_iter()
                .chain(independent_input)
                .min()
                .ok_or("Summary input capacity unknown")?;
            let span_start = src.iter().position(|i| i.id == span[0].id).unwrap_or(0);
            let previous_target = current
                .view
                .roots
                .iter()
                .filter(|n| {
                    src.iter()
                        .position(|i| n.source_item_ids.last() == Some(&i.id))
                        .is_some_and(|pos| pos < span_start)
                })
                .filter_map(|n| n.summary.record_context.as_ref().map(|c| c.target.as_str()))
                .next_back()
                .unwrap_or("");
            let mut calls = super::record_ops::Calls {
                op,
                usage: &mut usage,
                used: &mut jobs_used,
                stop: &stop,
                max,
                input_budget: summary_input,
                failed_after_prefix: false,
                draft,
            };
            let generated = if selecting {
                let result = calls.select(
                    span,
                    &children,
                    compact_budget,
                    selection_round,
                    &selected_nodes,
                );
                selection_round += 1;

                result
            } else {
                calls.summarize(
                    span,
                    &children,
                    hard.saturating_mul(p.chunk_budget_percent) / 100,
                    previous_target,
                )
            };
            let failed_after_prefix = calls.failed_after_prefix;
            let node = match generated {
                Ok(node) => node,
                Err(_) if !cp.new_nodes.is_empty() && !(op.interrupted)() => break,
                Err(error) => return Err(error),
            };
            if selecting {
                let old_ids = children
                    .iter()
                    .flat_map(|n| {
                        n.summary
                            .record_context
                            .as_ref()
                            .into_iter()
                            .flat_map(|c| c.records.iter().map(|r| r.id.as_str()))
                    })
                    .collect::<HashSet<_>>();
                selected_nodes.extend(
                    node.summary
                        .record_context
                        .as_ref()
                        .into_iter()
                        .flat_map(|c| c.records.iter())
                        .filter(|r| !old_ids.contains(r.id.as_str()))
                        .map(|r| r.id.clone()),
                );
            }
            let mut trial = current.clone();
            trial.view.roots.retain(|n| !node.children.contains(&n.id));
            trial.view.roots.push(node.clone());
            trial.view.roots.sort_by_key(|n| {
                src.iter()
                    .position(|i| n.source_item_ids.first() == Some(&i.id))
            });
            let next = op
                .selection(src, trial.clone(), reserve, &stop)?
                .tokens
                .ok_or("Lost token accounting during compaction")?;
            if next >= after {
                if let Some(first) = node.children.first() {
                    skipped.insert(first.clone());
                } else {
                    skipped.extend(node.source_item_ids);
                }
                if failed_after_prefix {
                    break;
                }
                continue;
            }
            current = trial;
            cp.node_digests.push(super::digest(&node));
            if node.summary.record_context.is_some() {
                cp.schema_version = 2;
            }
            cp.new_nodes.push(node);
            cp.root_node_ids = current.view.roots.iter().map(|n| n.id.clone()).collect();
            after = next;
            if failed_after_prefix {
                break;
            }
            if after <= target
                && op.depth == CompactionDepth::Normal
                && current
                    .view
                    .roots
                    .iter()
                    .all(|n| n.summary.record_context.is_none())
            {
                break;
            }
        }
        if cp.new_nodes.is_empty() && cp.masked_reasoning_ids.is_empty() {
            return Err("No candidate reduced the rendered request".into());
        }
        cp.input_after = after;
        cp.target_reached = after <= target;
        if after >= hard {
            return Err(
                "Request exceeds model context after compaction; protected input retained".into(),
            );
        }
        publish(op, src, &base, &mut cp, (hard, reserve), &authority, &stop)
    })();
    let status = if result.is_ok() {
        "succeeded"
    } else if stop() {
        "interrupted"
    } else {
        "failed"
    };
    let finish = json!({"operationId":id,"trigger":trigger,"status":status,"usage":usage,"inputBefore":count,"inputAfter":result.as_ref().ok().and_then(|r|r.tokens),"reason":if result.is_err(){Some("Compaction did not publish a checkpoint")}else{None}});
    crate::diagnostics::event(
        "INFO",
        "compaction.operation",
        json!({"sessionId":op.journal.id(),"operationId":id,"status":status,"usage":usage,"model":op.agent.model_name()}),
    );
    if result.is_ok() && !manual && !op.journal.is_persistent() {
        state.pending = Some((cp, finish, signature.clone(), authority.clone()));
    } else {
        op.journal.record(owner, "compaction_finished", finish)?;
    }
    match result {
        Err(e) if !manual && !(op.interrupted)() => {
            state.failed = Some(signature);
            if op.journal.metadata()?.authority_fingerprint() != authority {
                return Err("Native session authority changed during compaction".into());
            }
            state.cache.refresh(op.journal, op.turn, p)?;
            checked_fallback(op, state, hard, reserve, e, &authority)
        }
        other => other,
    }
}
fn checked_fallback(
    op: &Operation<'_>,
    state: &mut TurnCompactionState,
    hard: u64,
    reserve: Option<u64>,
    reason: String,
    authority: &str,
) -> Result<Selection, String> {
    let mut fallback = op.count_for_admission(
        &state.cache,
        state.cache.frontier.clone(),
        reserve,
        &mut state.count_retry,
        CountPhase::Fallback {
            hard,
            reason: reason.clone(),
        },
        authority,
    )?;
    if !fallback.tokens.is_some_and(|n| n < hard) {
        return Err(format!(
            "Request exceeds model context or fallback budget cannot be verified: {reason}"
        ));
    }
    fallback.message = format!("Compaction failed: {reason}. Using freshly checked prior context");
    Ok(fallback)
}
fn publish(
    op: &Operation<'_>,
    src: &[Item],
    base: &Frontier,
    cp: &mut Checkpoint,
    budget: (u64, Option<u64>),
    authority: &str,
    stop: &dyn Fn() -> bool,
) -> Result<Selection, String> {
    let (hard, reserve) = budget;
    let mut verified = base.clone();
    verified.apply(cp, src, true)?;
    // Tail records can arrive while counting. The compare-and-append below makes
    // this check atomic without holding the writer lock during provider I/O.
    for _ in 0..3 {
        if stop() {
            return Err("Compaction interrupted before publication".into());
        }
        let events = op.journal.snapshot_events()?;
        let current = items(&events, op.turn, op.policy)?;
        let prev = Frontier::load(&events, &current);
        if prev.view.checkpoint_id != base.view.checkpoint_id {
            return Err("Compaction predecessor changed".into());
        }
        for n in &verified.view.roots {
            let start = current
                .iter()
                .position(|i| n.source_item_ids.first() == Some(&i.id))
                .ok_or("Compaction sources changed")?;
            let covered = current
                .get(start..start + n.source_item_ids.len())
                .ok_or("Compaction sources changed")?;
            // Existing roots were already authorized by their checkpoint's pin
            // semantics. New policy pins cannot invalidate inherited coverage.
            let inherited =
                base.view.roots.iter().any(|previous| {
                    previous.id == n.id && super::digest(previous) == super::digest(n)
                });
            if !covered.iter().map(|i| &i.id).eq(&n.source_item_ids)
                || (!inherited && covered.iter().any(|i| i.pinned))
            {
                return Err("Compaction source or pin changed".into());
            }
        }
        let mut selection = op.selection(&current, verified.clone(), reserve, stop)?;
        let after = selection
            .tokens
            .ok_or("Compaction token count unavailable")?;
        if current.len() != src.len() {
            cp.input_before = op
                .selection(&current, base.clone(), reserve, stop)?
                .tokens
                .ok_or("Original context count unavailable after worker update")?;
        }
        cp.input_after = after;
        cp.target_reached = after <= hard.saturating_mul(op.policy.target_percent) / 100;
        selection.frontier.view.input_before = Some(cp.input_before);
        selection.frontier.view.input_after = Some(after);
        selection.frontier.view.target_reached = Some(cp.target_reached);
        if verified
            .view
            .roots
            .iter()
            .any(|n| n.summary.record_context.is_some())
        {
            let content = json!(verified
                .view
                .roots
                .iter()
                .filter(|n| n.summary.record_context.is_some())
                .map(|n| n.summary.visible())
                .collect::<Vec<_>>())
            .to_string();
            let compact_count = op
                .agent
                .estimate_summary_with_control(
                    &crate::models::SummaryRequest {
                        system_prompt: "",
                        content: &content,
                        max_output_tokens: reserve.unwrap_or(op.policy.merge_output_tokens),
                    },
                    stop,
                )?
                .ok_or("Compact budget count unavailable")?
                .tokens;
            cp.compact_budget_reached =
                Some(compact_count <= hard.saturating_mul(op.policy.compact_budget_percent) / 100);
            selection.frontier.view.compact_budget_reached = cp.compact_budget_reached;
        }
        if after >= hard || after >= cp.input_before {
            return Err("Compacted request no longer fits".into());
        }
        if stop() {
            return Err("Compaction interrupted before publication".into());
        }
        let owner = op.turn.unwrap_or(&cp.operation_id);
        if (op.turn.is_some() && !op.journal.is_persistent())
            || op
                .journal
                .record_if_current(
                    events.last().map_or(0, |e| e.sequence),
                    authority,
                    owner,
                    "compaction_checkpoint",
                    serde_json::to_value(&*cp).map_err(|_| "Could not serialize checkpoint")?,
                )?
                .is_some()
        {
            selection.message = format!(
                "Compacted context from {} to {} input tokens",
                cp.input_before, after
            );
            if cp.compact_budget_reached == Some(false) {
                selection.message.push_str(". Compact soft budget not reached; required context retained and complete request fits");
            }
            if !op
                .request
                .tools
                .iter()
                .any(|t| t.name == "read_session_events")
            {
                selection
                    .message
                    .push_str(". Evidence readback is unavailable to this agent");
            }
            return Ok(selection);
        }
    }
    Err("Session changed repeatedly during compaction".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        agents::{LocalAgent, LocalAgentDefinition},
        models::{
            ModelLimits, ModelProvider, ModelRequest, SummaryRequest, SummaryResponse,
            TokenEstimate,
        },
        observability::ObservabilityConfig,
        sessions::SessionStore,
    };
    use std::cell::Cell;
    struct BatchProbe(
        std::rc::Rc<std::cell::RefCell<Vec<Value>>>,
        Option<usize>,
        u64,
    );
    impl ModelProvider for BatchProbe {
        fn complete(&self, _: &ModelRequest) -> Result<String, String> {
            panic!("compaction must not run chat")
        }
        fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
            Ok(Some(ModelLimits {
                context_window: self.2,
                max_output_tokens: 4096,
            }))
        }
        fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
            Ok(Some(TokenEstimate {
                tokens: (r.system_prompt.len()
                    + r.user_prompt.len()
                    + r.history.iter().map(|m| m.content.len()).sum::<usize>())
                    as u64,
                estimated: true,
            }))
        }
        fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
            let payload: Value = serde_json::from_str(r.content).unwrap();
            self.0.borrow_mut().push(payload);
            if self.1 == Some(self.0.borrow().len() - 1) {
                return Err("later batch failed".into());
            }
            Ok(SummaryResponse {
                content: json!({"target":"batch goal","records":[{"action":"review history","change":"retained completed work"}],"signal":"done"}).to_string(),
                finish_reason: "stop".into(),
                usage: None,
            })
        }
    }
    #[test]
    fn completed_turns_share_one_generation_batch_when_they_fit() {
        check_completed_turn_batches(1_000_000, None);
    }
    #[test]
    fn later_batch_failure_stages_prefix_without_repeating_failed_sources() {
        check_completed_turn_batches(100_000, Some(1));
    }
    fn check_completed_turn_batches(context: u64, fail_after: Option<usize>) {
        let dir = tempfile::tempdir().unwrap();
        let sessions =
            SessionStore::new(dir.path(), ObservabilityConfig::load().unwrap().session).unwrap();
        let journal = sessions
            .open(None, None, chrono::Utc::now().fixed_offset())
            .unwrap();
        for index in 0..50 {
            let turn = journal.start_turn(&format!("request {index}")).unwrap();
            journal
                .record(
                    &turn,
                    "assistant",
                    json!({"content":format!("completed work {index}").repeat(20),"status":"succeeded"}),
                )
                .unwrap();
            journal.finish_turn(&turn, "succeeded").unwrap();
        }
        let seen = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        let def = LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'").unwrap();
        let agent = LocalAgent::new(def, Box::new(BatchProbe(seen.clone(), fail_after, context)));
        let policy = EventCompactionPolicy {
            recent_exchanges: 0,
            request_batch_size: if fail_after.is_some() { 1 } else { 3 },
            ..Default::default()
        };
        let selection = operate(
            &mut Operation {
                journal: &journal,
                agent: &agent,
                request: ContextPreparationRequest {
                    input: "",
                    tools: &[],
                    images: &[],
                    latest_usage: None,
                },
                turn: None,
                native_envelope: false,
                depth: CompactionDepth::Deep,
                policy: &policy,
                retry: &Default::default(),
                interrupted: &|| false,
                progress: &mut |_| {},
            },
            &mut Default::default(),
        );
        assert_eq!(
            seen.borrow().len(),
            if fail_after.is_some() { 2 } else { 1 },
            "small completed turns should fill one batch"
        );
        let selection = selection.unwrap();
        let events = journal.snapshot_events().unwrap();
        let src = items(&events, None, &policy).unwrap();
        let frontier = Frontier::load(&events, &src);
        assert!(frontier.view.warnings.is_empty());
        assert_eq!(frontier.view.roots.len(), 1);
        let covered = &frontier.view.roots[0].source_item_ids;
        if fail_after.is_some() {
            assert!(covered.len() < src.len());
            assert!(selection
                .history
                .iter()
                .any(|m| m.content.contains("completed work 49")));
        } else {
            assert_eq!(covered.len(), src.len());
        }
        assert_eq!(
            *covered,
            src[..covered.len()]
                .iter()
                .map(|i| i.id.clone())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            seen.borrow()[0]["sources"].as_array().unwrap().len(),
            covered.len()
        );
        assert!(selection
            .history
            .iter()
            .any(|m| m.content.contains("batch goal")));
    }
    struct Appending {
        journal: SessionJournal,
        turn: String,
        cancel: std::rc::Rc<Cell<bool>>,
        stop: bool,
        failure: Option<bool>,
    }
    impl ModelProvider for Appending {
        fn complete(&self, _: &ModelRequest) -> Result<String, String> {
            panic!("maintenance cannot execute chat")
        }
        fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
            Ok(Some(ModelLimits {
                context_window: 20000,
                max_output_tokens: 1000,
            }))
        }
        fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
            Ok(Some(TokenEstimate {
                tokens: (r.user_prompt.len()
                    + r.system_prompt.len()
                    + r.history.iter().map(|m| m.content.len()).sum::<usize>())
                    as u64,
                estimated: true,
            }))
        }
        fn summarize(&self, _: &SummaryRequest) -> Result<SummaryResponse, String> {
            self.journal.record(
                &self.turn,
                "child_run_started",
                json!({"agentRunId":if self.failure==Some(true){"worker-after-snapshot".repeat(450)}else{"worker-after-snapshot".into()}}),
            )?;
            if self.failure.is_some() {
                return Err("Summary failed after worker append".into());
            }
            if self.stop {
                self.cancel.set(true)
            }
            Ok(SummaryResponse{content:json!({"target":"old work","records":[{"action":"Retain work","change":"old work"}],"signal":"done"}).to_string(),finish_reason:"stop".into(),usage:None})
        }
    }
    #[test]
    fn concurrent_child_append_is_in_recounted_payload_and_stop_discards_candidate() {
        for (stop, failure) in [
            (false, None),
            (true, None),
            (false, Some(false)),
            (false, Some(true)),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let sessions =
                SessionStore::new(dir.path(), ObservabilityConfig::load().unwrap().session)
                    .unwrap();
            let journal = sessions
                .open(None, None, chrono::Utc::now().fixed_offset())
                .unwrap();
            for input in ["earlier input ".repeat(850), "tail1".into(), "tail2".into()] {
                let turn = journal.start_turn(&input).unwrap();
                journal
                    .record(
                        &turn,
                        "assistant",
                        json!({"content":"answer","status":"succeeded"}),
                    )
                    .unwrap();
                journal.finish_turn(&turn, "succeeded").unwrap();
            }
            let turn = journal.start_turn("next question").unwrap();
            let cancel = std::rc::Rc::new(Cell::new(false));
            let def=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='sys'\nconversation_title_prompt='title'").unwrap();
            let agent = LocalAgent::new(
                def,
                Box::new(Appending {
                    journal: journal.clone(),
                    turn: turn.clone(),
                    cancel: cancel.clone(),
                    stop,
                    failure,
                }),
            );
            let policy = EventCompactionPolicy {
                auto_enabled: true,
                trigger_percent: 50,
                target_percent: 40,
                ..Default::default()
            };
            let result = operate(
                &mut Operation {
                    journal: &journal,
                    agent: &agent,
                    request: ContextPreparationRequest {
                        input: "next question",
                        tools: &[],
                        images: &[],
                        latest_usage: None,
                    },
                    native_envelope: false,
                    turn: Some(&turn),
                    depth: CompactionDepth::Normal,
                    policy: &policy,
                    retry: &Default::default(),
                    interrupted: &|| cancel.get(),
                    progress: &mut |_| {},
                },
                &mut Default::default(),
            );
            let events = journal.snapshot_events().unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == "compaction_checkpoint")
                    .count(),
                usize::from(!stop && failure.is_none())
            );
            if stop || failure == Some(true) {
                assert!(result.is_err())
            } else {
                let selected = result.unwrap();
                assert!(selected
                    .history
                    .iter()
                    .any(|m| m.content.contains("worker-after-snapshot")));
                assert_eq!(
                    selected
                        .history
                        .iter()
                        .any(|m| m.content.contains("old work")),
                    failure.is_none()
                );
            }
        }
    }
    #[test]
    fn raw_batches_preserve_pin_coverage_skip_owner_and_active_boundaries() {
        use crate::conversations::MessageRole;
        let time = chrono::Utc::now();
        let original = (1..=3)
            .map(|sequence| {
                let event = crate::sessions::SessionEvent {
                    session_id: Default::default(),
                    turn_id: format!("turn-{sequence}"),
                    sequence,
                    timestamp: time,
                    kind: "context_evidence".into(),
                    version: 1,
                    truncated: false,
                    data: json!({"agentRunId":"parent"}),
                };
                Item::new(
                    &event,
                    "/output",
                    ConversationMessage {
                        role: MessageRole::Assistant,
                        created_at: time,
                        content: "completed work".into(),
                    },
                )
            })
            .collect::<Vec<_>>();
        for boundary in ["pin", "coverage", "skip", "owner", "active"] {
            let mut src = original.clone();
            let mut roots = vec![];
            let mut skipped = HashSet::new();
            let mut active = None;
            match boundary {
                "pin" => src[1].pinned = true,
                "coverage" => roots.push(
                    Node::new(
                        &src[1..2],
                        &[],
                        super::super::checkpoint::StructuredSummary::from_records(
                            super::super::RecordContext {
                                target: "goal".into(),
                                records: vec![super::super::Record::new(
                                    "read".into(),
                                    "completed work".into(),
                                )],
                            },
                            &src[1..2],
                        ),
                    )
                    .unwrap(),
                ),
                "skip" => {
                    skipped.insert(src[1].id.clone());
                }
                "owner" => src[1].owner = "child".into(),
                "active" => active = Some("turn-2"),
                _ => unreachable!(),
            }
            let (span, _) = job(&src, &roots, active, &skipped).unwrap();
            assert_eq!(span.len(), 1, "must stop before {boundary}");
            assert_eq!(span[0].id, src[0].id);
        }
    }
    #[test]
    fn leaf_and_cleanup_jobs_do_not_mix_parent_and_child_owners() {
        use crate::conversations::{ConversationMessage, MessageRole};
        let time = chrono::Utc::now();
        let items = (1..=2)
            .map(|seq| {
                let e = crate::sessions::SessionEvent {
                    session_id: Default::default(),
                    turn_id: "same-turn".into(),
                    sequence: seq,
                    timestamp: time,
                    kind: "assistant".into(),
                    version: 1,
                    truncated: false,
                    data: json!({"agentRunId":if seq==1{"parent"}else{"child"},"content":"work"}),
                };
                Item::new(
                    &e,
                    "/content",
                    ConversationMessage {
                        role: MessageRole::Assistant,
                        created_at: time,
                        content: "work".into(),
                    },
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(job(&items, &[], None, &HashSet::new()).unwrap().0.len(), 1);
        let nodes = items
            .iter()
            .map(|i| {
                Node::new(
                    std::slice::from_ref(i),
                    &[],
                    super::super::checkpoint::StructuredSummary::from_records(
                        super::super::RecordContext {
                            target: "goal".into(),
                            records: vec![super::super::Record::new(
                                "inspect".into(),
                                "read file".into(),
                            )],
                        },
                        std::slice::from_ref(i),
                    ),
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            record_job(&items, &nodes, &HashSet::new(), None)
                .unwrap()
                .1
                .len(),
            1
        );
    }
}
