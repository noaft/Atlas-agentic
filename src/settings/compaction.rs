use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::sessions::compaction::EventCompactionPolicy;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CompactionSettings {
    pub global: Option<EventCompactionPolicy>,
    pub models: BTreeMap<String, BTreeMap<String, EventCompactionPolicy>>,
}

impl CompactionSettings {
    pub(super) fn validate(&self) -> Result<(), String> {
        if let Some(policy) = &self.global {
            policy.validate()?;
        }
        for (source, models) in &self.models {
            for (model, policy) in models {
                validate_scope(source, model)?;
                policy.validate()?;
            }
        }
        Ok(())
    }

    pub fn apply(&mut self, patch: CompactionSettingsPatch) -> Result<(), String> {
        // Validate the entire patch before applying any changes.
        if let Some(global) = &patch.global {
            if let Some(policy) = &global.policy {
                policy.validate()?;
            }
        }
        let mut seen = BTreeSet::new();
        for model in &patch.models {
            validate_scope(&model.source_id, &model.model)?;
            if !seen.insert((&model.source_id, &model.model)) {
                return Err("Duplicate model compaction override".into());
            }
            if let Some(policy) = &model.policy {
                policy.validate()?;
            }
        }
        if let Some(global) = patch.global {
            self.global = global.policy;
        }
        for model in patch.models {
            if let Some(policy) = model.policy {
                self.models
                    .entry(model.source_id)
                    .or_default()
                    .insert(model.model, policy);
            } else if let Some(models) = self.models.get_mut(&model.source_id) {
                models.remove(&model.model);
                if models.is_empty() {
                    self.models.remove(&model.source_id);
                }
            }
        }
        Ok(())
    }
}

fn validate_scope(source_id: &str, model: &str) -> Result<(), String> {
    if source_id.len() != 64
        || !source_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        || model.trim().is_empty()
        || model.trim() != model
    {
        return Err("Invalid source or model for compaction override".into());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionSettingsPatch {
    pub global: Option<GlobalCompactionPatch>,
    #[serde(default)]
    pub models: Vec<ModelCompactionPatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GlobalCompactionPatch {
    pub policy: Option<EventCompactionPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCompactionPatch {
    pub source_id: String,
    pub model: String,
    pub policy: Option<EventCompactionPolicy>,
}
