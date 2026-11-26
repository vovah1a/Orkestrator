import type {Task, UsageDimension, UsageFilters, UsageTotals} from "../contracts";
import type {query} from "../ipc";

export function totalText(t:Pick<UsageTotals,"sessions"|"total"|"incomplete">){
  if(!t.sessions)return "Нет учтённых попыток";
  return (t.total??"—")+(t.incomplete?" · неполных попыток "+t.incomplete:"");
}
const labels={model:"Модель",chat:"Чат",workflow:"Тип задачи",stage:"Этап"};
const statuses:Record<string,string>={completed:"Завершена",succeeded:"Завершена",failed:"Ошибка",cancelled:"Отменена",interrupted:"Прервана"};
export function mountUsage(read:typeof query,safe:(work:()=>void|Promise<void>)=>void){
  const get=(id:string)=>document.getElementById(id)!;
  const select=get("usageGroup") as HTMLSelectElement;
  const filters:UsageFilters={},names:UsageFilters={};
  let groupPage=0,detailPage=0;
  function button(label:string,click:()=>void){
    const b=document.createElement("button");b.type="button";b.className="btn";b.textContent=label;b.onclick=click;return b;
  }
  function reset(){for(const k of Object.keys(labels) as UsageDimension[]){delete filters[k];delete names[k];}groupPage=detailPage=0;}
  async function draw(){
    const groupBy=select.value as UsageDimension;
    const r=await read({type:"usageReport",groupBy,filters:{...filters},groupPage,detailPage});
    const t=r.summary;
    get("usageSummary").textContent=t.sessions?
      "Известный расход "+totalText(t)+" · вход "+(t.input??"—")+" · выход "+(t.output??"—")+" · кэш "+(t.cache??"—")+" · попыток "+t.sessions+" · без данных о кэше "+t.unknownCache:
      totalText(t);
    const selected=Object.keys(filters) as UsageDimension[];
    get("usageReset").hidden=!selected.length;
    get("usageFilters").replaceChildren(...selected.map(k=>button(labels[k]+" · "+names[k]+" ×",()=>safe(async()=>{
      delete filters[k];delete names[k];groupPage=detailPage=0;await draw();
    }))));
    get("usageRows").replaceChildren(...r.groups.map(g=>{
      const row=document.createElement("tr"),heading=document.createElement("th");
      heading.append(button(g.name,()=>safe(async()=>{filters[groupBy]=g.id;names[groupBy]=g.name;groupPage=detailPage=0;await draw();})));
      row.append(heading);
      for(const value of [g.totals.sessions,g.totals.input,g.totals.output,g.totals.cache,totalText(g.totals)]){
        const td=document.createElement("td");td.textContent=String(value??"—");row.append(td);
      }
      return row;
    }));
    get("usageDetails").replaceChildren(...r.details.map(d=>{
      const detail=document.createElement("details"),title=document.createElement("summary"),body=document.createElement("p");
      title.textContent=[d.snapshot.chatName,d.snapshot.stageName,"Попытка "+d.ordinal,statuses[d.status]??d.status].join(" · ");
      body.textContent=[d.id,d.parent?"Родитель "+d.parent:"",d.snapshot.modelName,d.snapshot.workflowName,"Вход "+(d.totals.input??"—"),"Выход "+(d.totals.output??"—"),"Кэш "+(d.totals.cache??"—")].filter(Boolean).join(" · ");
      detail.append(title,body);return detail;
    }));
    get("groupPrev").hidden=!groupPage;get("groupNext").hidden=!r.moreGroups;
    get("detailPrev").hidden=!detailPage;get("detailNext").hidden=!r.moreDetails;
  }
  select.onchange=()=>safe(async()=>{groupPage=0;await draw();});
  get("usageReset").onclick=()=>safe(async()=>{reset();await draw()});
  for(const [id,change] of [["groupPrev",()=>groupPage--],["groupNext",()=>groupPage++],["detailPrev",()=>detailPage--],["detailNext",()=>detailPage++]] as const){
    get(id).onclick=()=>safe(async()=>{change();await draw()});
  }
  return async(task:Task|null)=>{
    reset();select.value="model";
    if(task){filters.chat=task.id;names.chat=task.title;}
    await draw();(get("usage") as HTMLDialogElement).showModal();
  };
}
