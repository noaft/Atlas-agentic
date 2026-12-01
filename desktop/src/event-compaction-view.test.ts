import {expect,test} from "vitest";
import {createEventCompactionView} from "./event-compaction-view";
const checkpoint={checkpointId:"cp1",roots:[{id:"n1",level:0,sourceRanges:[{start:2,endExclusive:9}],summary:{intent:[{text:"Preserve goal <script>bad</script>",evidence:"reported",sources:["2:/input:v1"]}],constraints:[],decisions:[],actions:[],verification:[],unresolved:[{text:"Tool outcome unknown",evidence:"observed",sources:["8:/outcome:v1"]}],remaining:[],references:["2:/input:v1"]}}],warnings:[],inputBefore:9000,inputAfter:4000,targetReached:true};
test("inspector keeps the raw transcript separate and renders safe source-attributed summaries",()=>{
 let deep=0;const view=createEventCompactionView(()=>deep++);view.update({sessionId:"a",view:checkpoint,error:null,busy:false});
 expect(view.element.textContent).toContain("9,000 → 4,000");expect(view.element.textContent).toContain("Events 2–8");expect(view.element.textContent).toContain("Tool outcome unknown");expect(view.element.querySelector("script")).toBeNull();
 view.element.querySelector<HTMLButtonElement>("button")!.click();expect(deep).toBe(1);
 const details=view.element.querySelector<HTMLDetailsElement>("details")!;details.open=true;
 view.update({sessionId:"a",view:checkpoint,error:null,busy:true});expect(view.element.querySelector<HTMLDetailsElement>("details")?.open).toBe(true);expect(view.element.querySelector<HTMLButtonElement>("button")!.disabled).toBe(true);
 view.update({sessionId:"b",view:checkpoint,error:null,busy:false});expect(view.element.querySelector<HTMLDetailsElement>("details")?.open).toBe(false);
});
test("invalid checkpoint warnings and inspection failures remain visible without summaries",()=>{
 const view=createEventCompactionView(()=>{});view.update({sessionId:"a",view:{...checkpoint,checkpointId:null,roots:[],warnings:["Ignored invalid checkpoint"]},error:null,busy:false});expect(view.element.textContent).toContain("Ignored invalid checkpoint");
 view.update({sessionId:"a",view:null,error:"Could not load context summary",busy:false});expect(view.element.textContent).toContain("Could not load context summary");
});

test("summary usage stays separate and shows unknown attempts even after failed compact",()=>{
 const view=createEventCompactionView(()=>{});
 view.update({sessionId:"a",view:{...checkpoint,checkpointId:null,roots:[],lastOperationStatus:"failed",lastOperationUsage:[{model:"summary-model",inputTokens:120,outputTokens:20,totalTokens:140},null]},error:null,busy:false});
 expect(view.element.hidden).toBe(false);expect(view.element.textContent).toContain("Summary usage: 120 input · 20 output");expect(view.element.textContent).toContain("1 attempt with unavailable usage");
});

 test("record inspector renders Target and action/change without source claims",()=>{
 const view=createEventCompactionView(()=>{});
 const recordView={...checkpoint,roots:[{...checkpoint.roots[0],summary:{...checkpoint.roots[0].summary,recordContext:{target:"Fix login",records:[{id:"r1",action:"Bound retry",change:"Changed src/auth.rs; not tested <script>bad</script>"}]}}}]};
 view.update({sessionId:"a",view:recordView,error:null,busy:false});
 expect(view.element.textContent).toContain("Fix login");expect(view.element.textContent).toContain("Bound retry");expect(view.element.textContent).toContain("src/auth.rs");expect(view.element.textContent).not.toContain("Events 2–8");expect(view.element.querySelector("script")).toBeNull();
 });
