import type { Workflow } from "./contracts";

export function moveStage(w:Workflow,id:string,direction:number):Workflow {
  const i=w.stages.findIndex(s=>s.id===id), j=i+direction;
  if(i<0||j<0||j>=w.stages.length)return w;
  const stages=w.stages.slice();
  [stages[i],stages[j]]=[stages[j],stages[i]];
  return {...w,stages};
}
export function removeStage(w:Workflow,id:string):Workflow {
  if(w.stages.some(s=>s.id!==id && (s.successRoute===id||s.errorRoute===id)))throw Error("Исправьте входящие маршруты этого этапа");
  if(w.stages.length===1)throw Error("Процесс должен содержать хотя бы один этап");
  return {...w,retiredStageIds:[...(w.retiredStageIds??[]),id],stages:w.stages.filter(s=>s.id!==id)};
}
export function duplicateWorkflow(w:Workflow,id:string):Workflow {
  const draft=structuredClone(w),ids=new Map(draft.stages.map(s=>[s.id,crypto.randomUUID()]));
  for(const s of draft.stages){
    s.id=ids.get(s.id)!;s.successRoute=ids.get(s.successRoute)??s.successRoute;s.errorRoute=ids.get(s.errorRoute)??s.errorRoute;
  }
  return {...draft,id,name:w.name+" — копия",retiredStageIds:[]};
}
