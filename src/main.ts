import "./styles/base.css";
import {mountTransfer} from "./views/transfer";
import {mountUsage} from "./views/usage";
import {mountSettings} from "./views/settings";
import * as ipc from "./ipc";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type { Catalog, EffectivePlan, Task, TaskCommand } from "./contracts";
import {WorkspaceState} from "./state";
import {board,description,labels} from "./views/board";
import {messages,stages} from "./views/task";
import {history} from "./views/history";

export type WorkspaceApi = typeof ipc;
const el=<T extends HTMLElement=HTMLElement>(id:string)=>document.getElementById(id) as T;
const select=(id:string)=>el<HTMLSelectElement>(id);
const text=(id:string)=>el<HTMLInputElement>(id);
const dialog=(id:string)=>el<HTMLDialogElement>(id);

function options(id:string,items:{id:string;name:string}[],placeholder:string){
  const s=select(id), old=s.value;
  s.replaceChildren(new Option(placeholder,""),...items.map(v=>new Option(v.name,v.id)));
  if(items.some(v=>v.id===old))s.value=old;
}
function errorMessage(e:unknown){return typeof e==="object" && e && "message" in e ? String(e.message) : String(e)}

export async function mountWorkspace(api:WorkspaceApi){
  let catalog=await api.getCatalog();
  const state=new WorkspaceState();
  const snapshot=await api.query({type:"snapshot"});
  let cursor=snapshot.cursor;
  let tasks=snapshot.tasks, historyPage:typeof tasks;
  let active:Task|null=null,plan:EffectivePlan|null=null,msgBefore:string|null=null;
  let versionBefore:string|null=null;
  let decisionTarget:{id:string;digest:string}|null=null;
  let latestVersion:import("./contracts").Version|null=null;
  let draft="",timer:number|undefined,disposed=false;
  let queue=Promise.resolve();
  const report=(e:unknown)=>{el("error").hidden=false;el("error").textContent=errorMessage(e)};
  const run=(work:()=>void|Promise<void>)=>{const result=queue.then(work);queue=result.catch(report);return result};
  const safe=(work:()=>void|Promise<void>)=>{void run(work).catch(()=>{})};
  const use=(id:string,fn:()=>void|Promise<void>)=>{el(id).onclick=()=>safe(fn)};
  const command=(expectedRevision:number,command:TaskCommand)=>api.dispatch({expectedRevision,command,generation:cursor.generation,requestId:crypto.randomUUID()});
  const input=el<HTMLTextAreaElement>("body");
  const theme=await api.query({type:"theme"});select("theme").value=theme.theme;
  const media=matchMedia("(prefers-color-scheme: dark)");
  const applyTheme=()=>{document.documentElement.dataset.theme=select("theme").value==="system"?(media.matches?"dark":"light"):select("theme").value};
  applyTheme();media.addEventListener("change",applyTheme);
  select("theme").onchange=()=>safe(async()=>{const next=select("theme").value;const r=await command(theme.revision,{type:"setTheme",theme:next});theme.theme=next;theme.revision=r.revision;applyTheme()});

  mountTransfer(api,()=>run(flush));
  const usage=mountUsage(api.query,safe);
  use("usageBtn",()=>usage(null));
  use("chatUsage",()=>usage(active));
  function populate(c:Catalog){
    options("projectFilter",c.projects,"Все проекты");options("historyProject",c.projects,"Все проекты");
    options("newProject",c.projects,"Без назначения");options("newWorkflow",c.workflows,"Без назначения");
  }
  function drawBoard(){
    const visible=state.visible(tasks.items);
    board(el("lanes"),visible,catalog,state.selected,id=>safe(()=>openTask(id)));
    el("summary").textContent="Задач на доске · "+visible.length;
    el("moreTasks").hidden=!tasks.nextCursor;
  }
  function drawHistory(){
    history(el("historyItems"),historyPage.items,catalog,
      id=>safe(async()=>{await openTask(id);dialog("history").close()}));el("moreHistory").hidden=!historyPage.nextCursor;
  }
  async function flush(){
    clearTimeout(timer);
    if(!active || input.value===draft)return;
    const body=input.value;
    const result=await command(active.revision,{type:"saveDraft",taskId:active.id,body});
    active.revision=result.revision;draft=body;
  }
  async function loadMessages(before:number|null){
    if(!active)return;
    const page=await api.query({type:"messages",taskId:active.id,before});
    msgBefore=page.nextCursor;el("prevMessages").hidden=!msgBefore;
    messages(el("messages"),page.items);
  }
  async function loadVersions(before:number|null){
    if(!active)return;
    const page=await api.query({type:"evidence",taskId:active.id,before});
    const describe=(v:typeof page.items[number])=>v.kind+" · версия "+v.ordinal+" · "+(v.decision??"Решение ожидается");
    if(before===null){
      latestVersion=page.items[0]??null;const target=page.items.find(v=>v.id===decisionTarget?.id);
      el("version").textContent=decisionTarget?"К решению · "+(target?describe(target):"версия "+decisionTarget.id)+" · "+decisionTarget.digest:latestVersion?describe(latestVersion):"";
    }
    el("versions").replaceChildren(...page.items.map(v=>{const detail=document.createElement("details"),caption=document.createElement("summary"),body=document.createElement("pre"),more=document.createElement("button");
      caption.textContent=describe(v)+" · "+v.digest;more.textContent="Читать дальше";more.className="btn";more.hidden=true;
      detail.append(caption,body,more);let offset=0;const decoder=new TextDecoder();
      async function read(){const chunk=await api.readArtifact(v.digest,offset,16384);offset+=chunk.length;more.hidden=chunk.length<16384;body.append(document.createTextNode(decoder.decode(Uint8Array.from(chunk),{stream:!more.hidden})));}
      detail.ontoggle=()=>{if(detail.open && !body.hasChildNodes())safe(read);};more.onclick=()=>safe(read);return detail}));
    versionBefore=page.nextCursor;el("moreVersions").hidden=!versionBefore;
  }
  use("moreVersions",()=>loadVersions(Number(versionBefore)));
  async function openTask(id:string){
    input.disabled=true;
    try{
      await flush();
      const data=await api.query({type:"task",id});
      const currentPlan = data.config ? await api.resolvePlan(data.config).catch(e=>{report(e);return null}) : null;
      active=data.task;state.select(id);input.value=draft=data.draft;plan=currentPlan;
      el("empty").hidden=true;el("selected").hidden=false;
      el("taskTitle").textContent=active.title;el("meta").textContent=description(active,catalog);
      await executionState();
      el("archive").hidden=!active.archived && !["stopped","interrupted","completed"].includes(active.status);
      el("archive").textContent=active.archived?"Вернуть из архива":"В архив";
      stages(el("plan"),plan);await loadVersions(null);await loadMessages(null);drawBoard();
      el("taskTitle").focus();
    }finally{input.disabled=false}
  }
  async function executionState(){
    if(!active)return;
    const {reason,stage,decisionTarget:target}=await api.query({type:"executionState",taskId:active.id});
    decisionTarget=target;
    const reasons:Record<string,string>={
      capability_unverified:"Адаптер не подтвердил требуемую возможность этапа",
      imported_profile_unverified:"Проверьте импортированное подключение в настройках",
      code_changed:"Код изменился во время проверки", working_tree_changed:"Рабочая копия изменилась перед сменой профиля",
      code_state_unavailable:"Не удалось проверить состояние рабочего дерева",
      write_unavailable:"Этот профиль поддерживает только чтение", version_unverified:"Профиль не подтверждает версию модели",
      budget_exhausted:"Бюджет задачи исчерпан",unknown_usage:"Расход предыдущего вызова неизвестен",
      unbounded_usage:"Нет подтверждённого верхнего предела расхода",broker:"Управляемые субагенты недоступны",delegate_write_unavailable:"Делегирование с записью в рабочую папку недоступно",invalid_result_json:"CLI вернул результат с неверной структурой",multiple_stage_results:"Адаптер вернул несколько итогов одного этапа",
      tool_policy:"Профиль не обеспечивает ограничения инструментов",auth:"Требуется штатная авторизация CLI",
      technical_unavailable:"Сервис недоступен",rate_limit:"Сервис ограничил частоту запросов",
      cli_version:"Установленная версия CLI не прошла проверку",timeout:"Истекло время попытки",
      check_command_required:"Для обязательной проверки нужен структурированный argv",requirements_changed:"Требуется новая версия материала",queue_restart:"Ожидание прервано при перезапуске",repository_busy:"Ожидание рабочей копии",slots_busy:"Ожидание свободного места",verification_required:"Для завершения требуются проверка кода и результаты обязательных команд",adapter_unavailable:"Адаптер исполнения недоступен",manual_decision:"Требуется решение по материалу",approval_required:"Требуется утверждённая рецензия",cycle_limit:"Достигнут лимит возвратов",attempt_limit:"Достигнут лимит попыток",inputs_changed:"Изменились требования или ограничения",workspace_restart:"Исполнение прервано при перезапуске",containment_unavailable:"Недоступна необходимая изоляция",user_stop:"Остановлено пользователем",prepared:"Попытка зарезервирована",workflow_finished:"Процесс завершён"};
    el("decision").textContent=[labels[active.status],stage,reason?(reasons[reason]??reason):plan?.errors[0]?.message].filter(Boolean).join(" · ");
    const resume=["stopped","interrupted","blocked"].includes(active.status);
    const start=el<HTMLButtonElement>("start");
    start.textContent=resume?"Возобновить":"Запустить";
    const waiting=active.status==="queued" && (reason==="repository_busy" || reason==="slots_busy");
    start.hidden=waiting || active.archived || (!resume && active.status!=="queued");start.disabled=!plan?.runnable;
    el("stop").hidden=active.archived || (!waiting && !["running","awaiting_decision"].includes(active.status));
    el<HTMLButtonElement>("approve").disabled=el<HTMLButtonElement>("returnVersion").disabled=!decisionTarget;
    el("approve").hidden=el("returnVersion").hidden=active.status!=="awaiting_decision";
  }
  async function runCommand(type:"startTask"|"resumeTask"|"stopTask"){
    if(!active)return;await flush();
    const id=active.id;
    const {task}=await api.query({type:"task",id});
    await command(task.revision,{type,taskId:id});await openTask(id);await refresh();
  }
  use("start",()=>runCommand(active?.status==="queued"?"startTask":"resumeTask"));
  use("stop",()=>runCommand("stopTask"));
  async function decide(kind:"approve"|"return"){
    if(!active||!decisionTarget)return;
    const comment=kind==="return"?window.prompt("Причина возврата"):"";if(comment===null)return;
    await flush();
    await command(active.revision,{type:"decideArtifact",taskId:active.id,decision:{kind,comment,versionId:decisionTarget.id,digest:decisionTarget.digest}});
    await openTask(active.id);await refresh();
  }
  use("approve",()=>decide("approve"));use("returnVersion",()=>decide("return"));
  function tab(stagesOpen:boolean){
    for(const [id,visible,pane] of [["chatTab",!stagesOpen,"chatPane"],["stagesTab",stagesOpen,"stagesPane"]] as const){
      el(id).setAttribute("aria-selected",String(visible));el(id).tabIndex=visible?0:-1;el(pane).hidden=!visible;
    }
  }
  for (const id of ["chatTab","stagesTab"]){
    use(id,()=>tab(id==="stagesTab"));
    el(id).onkeydown=e=>{if(["ArrowLeft","ArrowRight","Home","End"].includes(e.key)){e.preventDefault();const next=e.key==="End" || (e.key!=="Home" && id==="chatTab");tab(next);el(next?"stagesTab":"chatTab").focus()}};
  }
  input.oninput=()=>{clearTimeout(timer);timer=window.setTimeout(()=>safe(flush),300)};
  input.onkeydown=e=>{if(e.key==="Enter"&&!e.shiftKey&&!e.isComposing){e.preventDefault();el<HTMLFormElement>("compose").requestSubmit()}};
  el<HTMLFormElement>("compose").onsubmit=e=>{e.preventDefault();safe(async()=>{
    if(!active||!input.value.trim())return;
    input.disabled=true;
    try{
      const r=await command(active.revision,{type:"appendMessage",taskId:active.id,body:input.value});
      active.revision=r.revision;input.value=draft="";await loadMessages(null);
    }finally{input.disabled=false;input.focus()}
  })};
  use("prevMessages",()=>loadMessages(Number(msgBefore)));
  use("archive",async()=>{if(!active)return;await flush();await command(active.revision,{type:"archiveTask",taskId:active.id,archived:!active.archived});await openTask(active.id);await refresh()});
  el<HTMLInputElement>("showCompleted").onchange=()=>safe(async()=>{state.showCompleted=el<HTMLInputElement>("showCompleted").checked;await refresh()});
  select("projectFilter").onchange=()=>{state.filter(select("projectFilter").value);drawBoard()};
  use("moreTasks",async()=>{tasks=await api.query({type:"tasks",archived:false,includeCompleted:state.showCompleted,before:Number(tasks.nextCursor)});drawBoard()});
  async function loadHistory(before:number|null){
    const date=text("date").value;
    const day=date?new Date(date+"T00:00:00"):null;
    const next=day?new Date(day):null;
    if(next)next.setDate(next.getDate()+1);
    historyPage=await api.query({type:"history",before,search:text("search").value,project:select("historyProject").value||null,
      status:select("historyStatus").value||null,fromMs:day?.getTime()??null,toMs:next?.getTime()??null});
    drawHistory();
  }
  use("historyBtn",async()=>{await loadHistory(null);dialog("history").showModal()});
  use("moreHistory",()=>loadHistory(Number(historyPage.nextCursor)));
  for(const id of ["historyProject","historyStatus","search","date"])el(id).oninput=()=>safe(()=>loadHistory(null));
  use("createBtn",()=>{dialog("create").showModal()});
  document.querySelectorAll<HTMLElement>("[data-close]").forEach(b=>b.onclick=()=>b.closest("dialog")!.close());
  el<HTMLFormElement>("newTask").onsubmit=e=>{e.preventDefault();safe(async()=>{
    await flush();
    const projectId=select("newProject").value,workflowId=select("newWorkflow").value;
    if(!!projectId!==!!workflowId)throw new Error("Для назначения выберите проект и процесс");
    const r=await command(0,{type:"createTask",title:text("title").value,description:text("description").value,
      config:projectId?{projectId,workflowId,modeId:"quality",overrides:{}}:null});
    el<HTMLFormElement>("newTask").reset();dialog("create").close();await refresh();select("projectFilter").value=projectId;state.filter(projectId);await openTask(r.id)
  })};
  async function refresh(){tasks=await api.query({type:"tasks",archived:false,includeCompleted:state.showCompleted,before:null});drawBoard()}
  async function listen(){
    if(disposed)return;
    const reply=await api.subscribe(cursor,()=>{if(!disposed)safe(listen)});
    if(reply.type!=="events")throw new Error("Неожиданный ответ подписки");
    const events=reply.value;if(!events.length)return;
    cursor={generation:cursor.generation,sequence:events[events.length-1].sequence};
    if(events.some(e=>e.kind==="catalogChanged")){catalog=await api.getCatalog();populate(catalog)}
    await refresh();
    if(active && events.some(e=>e.taskId===active?.id && ["messageAppended","queueAdvanced","attemptUpdated","taskInterrupted","taskResumed","taskStopped","taskStarted","artifactDecided"].includes(e.kind))){
      const {task}=await api.query({type:"task",id:active.id});active=task;await executionState();await loadVersions(null);
      el("archive").hidden=!task.archived && !["stopped","interrupted","completed"].includes(task.status);
      el("archive").textContent=task.archived?"Вернуть из архива":"В архив";
    }
    if(events.length===100)safe(listen);
  }
  const settings=mountSettings(api,command,async()=>{
    catalog=await api.getCatalog();populate(catalog);await refresh();
    if(active)await openTask(active.id);
  },()=>state.selected);
  use("settingsBtn",async()=>{await flush();await settings.open()});
  populate(catalog);drawBoard();await listen();
  const win=getCurrentWindow();
  let handlingClose=false;
  const requestClose=(event:KeyboardEvent)=>{
    if(event.ctrlKey && !event.altKey && !event.shiftKey && event.code==="KeyQ"){event.preventDefault();void win.close().catch(report);}
  };
  window.addEventListener("keydown",requestClose);
  function confirmExit():Promise<boolean>{
    const prompt=dialog("exitDialog");prompt.returnValue="cancel";
    return new Promise(resolve=>{prompt.addEventListener("close",()=>resolve(prompt.returnValue==="exit"),{once:true});prompt.showModal();});
  }
  const unlisten=await win.onCloseRequested(async event=>{
    event.preventDefault();if(handlingClose || !settings.discard())return;handlingClose=true;input.disabled=true;
    try{await run(async()=>{
      await flush();const running=await api.query({type:"activeTasks"});
      if(running.length && !(await confirmExit())){input.disabled=false;return;}
      await command(0,{type:"prepareClose"});
      try{await win.destroy();}catch(e){await command(0,{type:"cancelClose"});throw e;}
    })}catch(e){report(e);input.disabled=false}finally{handlingClose=false;}
  });
  return {openTask:(id:string)=>run(()=>openTask(id)),dispose:()=>{disposed=true;clearTimeout(timer);window.removeEventListener("keydown",requestClose);media.removeEventListener("change",applyTheme);unlisten()}};
}

mountWorkspace(ipc).catch(e=>{el("error").hidden=false;el("error").textContent=errorMessage(e)});
