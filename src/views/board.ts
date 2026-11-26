import type { Catalog, Task } from "../contracts";
export const labels: Record<string,string> = {
  queued:"В очереди",running:"В работе",awaiting_decision:"Ожидает решения",blocked:"Заблокирована",
  stopped:"Остановлена",interrupted:"Прервана",completed:"Завершена"
};
export function element<K extends keyof HTMLElementTagNameMap>(tag:K, text="", css="") {
  const el=document.createElement(tag); el.textContent=text; if(css) el.className=css; return el;
}
export function description(task: Task, c: Catalog) {
  const name=(items:{id:string;name:string}[],id?:string|null)=>items.find(v=>v.id===id)?.name ?? "не выбран";
  return "Проект · "+name(c.projects,task.projectId)+"   Процесс · "+name(c.workflows,task.workflowId)+"   Режим · "+name(c.modes,task.modeId);
}
export function card(t:Task,c:Catalog,selected:string|null,open:(id:string)=>void){
  const b=element("button","","task-item"+(selected===t.id?" active":"")); b.type="button"; b.dataset.taskId=t.id;
  b.append(element("span",labels[t.status]??t.status,"badge"),element("strong",t.title,"task-item-title"),element("span",description(t,c),"task-item-meta"));
  b.onclick=()=>open(t.id); return b;
}
export function board(root:HTMLElement, tasks:Task[],c:Catalog, selected:string|null, open:(id:string)=>void){
  root.replaceChildren();
  for(const [title,statuses] of [["Очередь",["queued"]],["Ожидают решения",["awaiting_decision"]],["В работе",["running"]],["Требуют внимания",["stopped","interrupted","blocked"]],["Завершённые",["completed"]]] as const){
    const items=tasks.filter(t=>(statuses as readonly string[]).includes(t.status));
    if (!items.length && title!=="Очередь") continue;
    const lane=element("section","","board-lane");
    const heading=element("h2",title,"lane-heading");heading.append(element("span",String(items.length),"lane-count"));lane.append(heading);
    for(const t of items)lane.append(card(t,c,selected,open));
    if (!items.length)lane.append(element("p","Задач нет","lane-empty"));
    root.append(lane);
  }
}
