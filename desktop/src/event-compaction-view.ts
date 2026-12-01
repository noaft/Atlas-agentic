import type {EventCompactionView} from "./types";
interface Input {sessionId: string; view: EventCompactionView | null; error: string | null; busy: boolean}
export function createEventCompactionView(onDeep: () => void) {
  const element=document.createElement("section");element.className="compaction-card";element.hidden=true;element.dataset.eventCompaction="";
  let signature="";let owner="";
  return {element,update(input:Input) {
    const next=JSON.stringify({sessionId:input.sessionId,view:input.view,error:input.error});
    if(next===signature) {const button=element.querySelector<HTMLButtonElement>("button");if(button)button.disabled=input.busy;return;}
    const wasOpen=owner===input.sessionId && element.querySelector<HTMLDetailsElement>("details")?.open;
    signature=next;owner=input.sessionId;element.replaceChildren();
    const view=input.view;
    element.hidden=!input.error && !view?.checkpointId && !view?.warnings.length && !view?.lastOperationStatus;
    if(element.hidden)return;
    for(const warning of [...(view?.warnings??[]),...(input.error?[input.error]:[])]) {
      const message=document.createElement("p");message.setAttribute("role","status");message.textContent=warning;element.append(message);
    }
    if(view?.lastOperationStatus) {
      const status=document.createElement("p");status.textContent=`Last compaction: ${view.lastOperationStatus}`;element.append(status);
    }
    if(view?.lastOperationUsage?.length) {
      const known=view.lastOperationUsage.filter((usage): usage is NonNullable<typeof usage>=>usage!==null);
      const unknown=view.lastOperationUsage.length-known.length;
      const usage=document.createElement("p");
      usage.textContent=known.length?`Summary usage: ${known.reduce((n,u)=>n+u.inputTokens,0).toLocaleString("en-US")} input · ${known.reduce((n,u)=>n+u.outputTokens,0).toLocaleString("en-US")} output`:"Summary usage unavailable";
      if(unknown)usage.textContent+=` · ${unknown} attempt${unknown===1?"":"s"} with unavailable usage`;
      element.append(usage);
    }
    if(view?.compactBudgetReached===false) {
      const warning=document.createElement("p");warning.textContent="Compact budget not reached; retained context fits the model.";element.append(warning);
    }
    if(!view?.checkpointId)return;
    const details=document.createElement("details");details.open=!!wasOpen;
    const label=document.createElement("summary");label.textContent="Earlier context summarized · View summary";details.append(label);
    if(view.inputBefore!==null && view.inputAfter!==null) {
      const tokens=document.createElement("p");tokens.textContent=`Input tokens: ${view.inputBefore.toLocaleString("en-US")} → ${view.inputAfter.toLocaleString("en-US")}${view.targetReached?"":" · Protected context retained"}`;details.append(tokens);
    }
    const headings={intent:"Goal",constraints:"Constraints",decisions:"Decisions",actions:"Actions",verification:"Verification",unresolved:"Unresolved",remaining:"Remaining"} as const;
    for(const node of view.roots) {
      const section=document.createElement("section");
      if(node.summary.recordContext) {
        const target=document.createElement("p");target.textContent=`Target: ${node.summary.recordContext.target}`;section.append(target);
        for(const record of node.summary.recordContext.records) {
          const entry=document.createElement("article");entry.dataset.compactRecord=record.id;
          const action=document.createElement("strong");action.textContent=record.action;
          const change=document.createElement("p");change.textContent=record.change;entry.append(action,change);section.append(entry);
        }
        details.append(section);continue;
      }
      const ranges=document.createElement("p");ranges.textContent=node.sourceRanges.map(r=>`Events ${r.start}–${r.endExclusive-1}`).join(", ");section.append(ranges);
      for(const [key,heading] of Object.entries(headings)) {
        const claims=node.summary[key as keyof typeof headings];if(!claims.length)continue;
        const title=document.createElement("strong");title.textContent=heading;section.append(title);
        for(const claim of claims) {
          const text=document.createElement("p");text.textContent=claim.text;
          const references=document.createElement("small");references.textContent=`${claim.evidence} · ${claim.sources.join(", ")}`;
          section.append(text,references);
        }
      }
      details.append(section);
    }
    const deep=document.createElement("button");deep.type="button";deep.className="compaction-action";deep.textContent="Compact further";deep.disabled=input.busy;deep.addEventListener("click",onDeep);
    details.append(deep);element.append(details);
  }};
}
