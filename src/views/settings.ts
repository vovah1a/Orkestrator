import type {WorkspaceApi} from "../main";
import type {Catalog, CatalogEdit, Entity, Named, Stage, Task, TaskCommand,TaskConfig, Workflow} from "../contracts";
import {moveStage,removeStage,duplicateWorkflow} from "../settings-state";
import {element} from "./board";
import {fields,group,policyFields,settingsFields,stageSettings,type Definition,type Draft} from "./settings-fields";
import {preview} from "./plan";

const sections={project:"Проекты",workflow:"Процессы",connection:"Подключения",mode:"Режимы",task:"Задачи",global:"Общие значения"};
type Section=keyof typeof sections;
const byId=<T extends HTMLElement=HTMLElement>(id:string)=>document.getElementById(id) as T;
const select=(id:string)=>byId<HTMLSelectElement>(id);
function button(root:HTMLElement,label:string,fn:()=>void){
  const b=element("button",label,"btn");b.type="button";b.onclick=fn;root.append(b);return b;
}
function choices(root:HTMLElement,label:string,items:Named[],value:string,change:(v:string)=>void){
  const wrap=element("label",label+" ");const s=element("select");
  for(const item of items)s.add(new Option(item.name,item.id));
  s.value=value;s.onchange=()=>change(s.value);wrap.append(s);root.append(wrap);return s;
}
const named=(...ids:string[])=>ids.map(id=>({id,name:id}));
const newStage=(kind:string,id=crypto.randomUUID() as string):Stage=>{
  const base={id,name:"Новый этап",settings:{},successRoute:"next",errorRoute:"stop"};
  if(kind==="manual")return {...base,type:"manual",approval:false};
  if(kind==="tool")return {...base,type:"tool",tool:""};
  return {...base,type:"model",requiredCapabilities:[]};
};
function fresh(section:Section):Draft{
  const base={id:crypto.randomUUID(),name:""};
  if(section==="project")return {...base,description:"",folder:null,defaults:{},policy:{
    allowedConnectionIds:null,allowedModelIds:null,allowedKinds:null,externalNetwork:true,readFiles:true,writeFiles:true,
    commands:true,tools:true,allowedTools:null,allowedFolders:null,protectedFolders:[],requireApproval:false,unknownUsage:"continue"
  }};
  if(section==="workflow")return {...base,defaults:{},stages:[newStage("model")]};
  return {...base,kind:"cli",modelId:"",command:"codex",args:[],envRefs:[],enabled:true,network:"unknown",contextLimit:null,
    capabilities:[],parameters:{},secretRef:null,cliAlias:null,expectedVersion:null,versionControl:"normal"};
}
type Save = (revision:number,command:TaskCommand)=>Promise<{revision:number}>;

export function mountSettings(api:WorkspaceApi,send:Save,afterSave:()=>Promise<void>,activeId:()=>string|null){
  const dialog=byId<HTMLDialogElement>("settings"),root=byId("fields");
  const error=byId("settingsError"),showError=(e:unknown)=>{error.textContent=e&&typeof e==="object"&&"message" in e?String(e.message):String(e)};
  let catalog:Catalog,revisions:Record<string,number>,tasks:Task[]=[];
  let section:Section="project",id="",draft:Draft={},dirty=false,creating=false,rev=0,stageId="";
  let busy=false;
  function action(fn:()=>Promise<void>){
    if(busy)return;
    busy=true;dialog.setAttribute("aria-busy","true");dialog.inert=true;
    fn().catch(showError).finally(()=>{busy=false;dialog.inert=false;dialog.removeAttribute("aria-busy")});
  }
  const changed=()=>{dirty=true;error.textContent=""};
  const discard=()=>!dirty||confirm("Отменить несохранённые изменения?");
  function items():Named[]{
    switch(section){
      case "global":return [{id:"global",name:"Общие значения"}];
      case "task":return tasks.map(t=>({id:t.id,name:t.title}));
      case "connection":return catalog.connections;
      case "mode":return catalog.modes;
      case "workflow":return catalog.workflows;
      case "project":return catalog.projects;
    }
  }
  async function refresh(){
    ({catalog,revisions}=await api.catalogSnapshot());
    // Keep only the current board/history page and the explicitly selected task.
    const board=await api.query({type:"tasks",archived:false,before:null}),old=await api.query({type:"tasks",archived:true,before:null});
    tasks=[...board.items,...old.items];
    const active=activeId();
    if(active && !tasks.some(t=>t.id===active))tasks.push((await api.query({type:"task",id:active})).task);
  }
  async function load(nextSection:Section,nextId=""){
    section=nextSection;select("section").value=section;const list=items();
    id=list.some(v=>v.id===nextId)?nextId:list[0]?.id??"";
    select("entity").replaceChildren(...list.map(v=>new Option(v.name+" · "+v.id,v.id)));select("entity").value=id;
    dirty=false;creating=false;stageId="";error.textContent="";byId("preview").replaceChildren();
    rev=revisions[section+"/"+id]??0;
    if(section==="task"&&id){
      const data=await api.query({type:"task",id});
      rev=data.task.revision;draft=structuredClone(data.config??{projectId:"",workflowId:"",modeId:"quality",overrides:{}});
    }else{draft=structuredClone(section==="global"?catalog.global:list.find(v=>v.id===id)??{}) as Draft}
    render();
  }
  function add(copy=false){
    if(!discard())return;
    const value=copy?structuredClone(draft):fresh(section);
    if(copy){
      if(section==="workflow")Object.assign(value,duplicateWorkflow(value as unknown as Workflow,crypto.randomUUID()));
      else{value.id=crypto.randomUUID();value.name=String(value.name)+" — копия"}
    }
    id=String(value.id);rev=0;draft=value;creating=true;dirty=true;stageId="";
    select("entity").add(new Option("Новый объект",id));select("entity").value=id;render();
  }
  function render(){
    root.replaceChildren();byId("preview").replaceChildren();const actions=byId("catalogActions");actions.replaceChildren();
    if(["project","connection","workflow"].includes(section)){
      button(actions,"Создать",()=>add());
      if(id && !creating){button(actions,"Дублировать",()=>add(true));button(actions,"Удалить",()=>action(async()=>{
        if(!discard()||!confirm("Удалить объект «"+String(draft.name)+"»?"))return;
        await send(rev,{type:"saveCatalogEntity",edit:{action:"delete",payload:{collection:section as "project"|"connection"|"workflow",id}}});
        await refresh();await load(section);await afterSave();
      }))}
    }
    byId<HTMLButtonElement>("saveSettings").disabled=!id;
    byId("previewBtn").hidden=section!=="task";
    if(!id){root.append(element("p","Нет объектов"));return}
    if(section!=="global"&&section!=="task"){
      root.append(element("p","ID · "+id));fields(root,draft,[["name","Название","text"]],changed);
    }
    switch(section){
      case "project":
        fields(root,draft,[["description","Описание","text"],["folder","Рабочая папка","nullableText"]],changed);
        fields(group(root,"Жёсткие правила проекта"),draft.policy as Draft,policyFields,changed);break;
      case "connection":connection();return;
      case "task":task();return;
      case "workflow":workflow();break;
    }
    const value=section==="global"?draft:draft.defaults as Draft;
    fields(group(root,section==="global"?"Общие параметры":"Переопределения"),value,settingsFields,changed,section!=="global");
  }
  function connection(){
    const status=element("p","Доступность модели не проверена");
    root.append(status);
    if(!creating)button(root,"Проверить установленный CLI",()=>action(async()=>{
      if(dirty){status.textContent="Сохраните профиль перед проверкой";return}
      const report=await api.probeConnection(id);
      status.textContent=report.cliVersion ? report.cliVersion+" · модель требует отдельного запуска" : "Поддерживаемый CLI для этого профиля не найден";
    }));
    const transport=()=>draft.kind==="api" || (draft.kind==="local"&&draft.transport==="http")?"http":"cli";
    const resetTransport=()=>{
      if(transport()==="http"){delete draft.command;draft.args=[];draft.envRefs=[];draft.endpoint??="";draft.adapter??=""}
      else{delete draft.endpoint;delete draft.adapter;draft.command??="";draft.args??=[];draft.envRefs??=[]}
      changed();render()
    };
    choices(root,"Тип",named("cli","api","local"),String(draft.kind),v=>{
      draft.kind=v;if(v==="local")draft.transport="cli";else delete draft.transport;resetTransport()
    });
    if(draft.kind==="local")choices(root,"Транспорт",named("cli","http"),String(draft.transport),v=>{draft.transport=v;resetTransport()});
    const transportFields:Definition[]=transport()==="http"?[["endpoint","HTTP(S) адрес","text"],["adapter","Формат адаптера","text"]]:
      [["command","Исполняемый файл","text"],["args","Аргументы, по одному на строку","list"],["envRefs","Имена переменных окружения","list"]];
    fields(root,draft,[["modelId","ID модели","text"],["cliAlias","CLI alias","nullableText"],["enabled","Включено","bool"],...transportFields,
      ["secretRef","Имя переменной с реквизитами","nullableText"],["network","Сеть",["unknown","external","offline"]],["contextLimit","Предел контекста","nullableInt"],
      ["capabilities","Возможности","list"],["parameters","Дополнительные параметры JSON","json"],["versionControl","Контроль версии",["normal","strict"]],
      ["expectedVersion","Ожидаемая версия","nullableText"]],changed);
  }
  function workflow(){
    const w=draft as unknown as Workflow;
    const area=group(root,"Этапы процесса");
    let s=w.stages.find(s=>s.id===stageId)??w.stages[0];if(!s)return;
    stageId=s.id;
    choices(area,"Этап",w.stages,stageId,v=>{stageId=v;render()});
    const edits=element("div","","toolbar-actions");area.append(edits);
    button(edits,"Добавить этап",()=>{s=newStage("model");w.stages.push(s);stageId=s.id;changed();render()});
    for(const [label,delta] of [["Выше",-1],["Ниже",1]] as const)button(edits,label,()=>{Object.assign(w,moveStage(w,s.id,delta));changed();render()});
    button(edits,"Удалить этап",()=>{try{Object.assign(w,removeStage(w,s.id));changed();render()}catch(e){showError(e)}});
    choices(area,"Тип этапа",named("model","manual","tool"),s.type,type=>{
      w.stages[w.stages.indexOf(s)]={...newStage(type,s.id),name:s.name,successRoute:s.successRoute,errorRoute:s.errorRoute};
      changed();render();
    });
    const stage=s as unknown as Draft;
    fields(area,stage,[["name","Название этапа","text"],["inputs","Входы","text"],["output","Результат","text"]],changed);
    const routes=[...named("next","stop","finish"),...w.stages];
    for(const key of ["successRoute","errorRoute"] as const)choices(area,key==="successRoute"?"При успехе":"При ошибке",routes,s[key],v=>{s[key]=v;changed()});
    const kindFields:Definition[]=s.type==="manual"?[["approval","Ручное утверждение","bool"]]:s.type==="tool"?[["tool","Инструмент","text"]]:
      [["role","Роль","nullableText"],["requiredCapabilities","Требуемые возможности","list"]];
    fields(area,stage,kindFields,changed);
    s.access??={externalNetwork:false,command:false,readPaths:[],writePaths:[]};
    fields(group(area,"Запрос доступа"),s.access,[["externalNetwork","Внешняя сеть","bool"],["command","Команды","bool"],["readPaths","Чтение путей","list"],["writePaths","Запись путей","list"]],changed);
    fields(group(area,"Параметры этапа"),s.settings,stageSettings(s.type),changed,true);
  }
  function task(){
    const t=draft as unknown as TaskConfig;
    for(const [label,key,opts] of [["Проект","projectId",catalog.projects],["Процесс","workflowId",catalog.workflows],["Режим","modeId",catalog.modes]] as const){
      choices(root,label,[{id:"",name:"Выберите"},...opts],t[key],v=>{t[key]=v;if(key==="workflowId")delete t.overrides.stages;changed();render()});
    }
    fields(group(root,"Параметры задачи"),t.overrides,settingsFields,changed,true);
    const flow=catalog.workflows.find(w=>w.id===t.workflowId);
    if(flow){
      const s=flow.stages.find(v=>v.id===stageId)??flow.stages[0];
      choices(root,"Этап",flow.stages,s.id,v=>{stageId=v;render()});
      t.overrides.stages??={};t.overrides.stages[s.id]??={};
      fields(group(root,"Параметры этапа задачи"),t.overrides.stages[s.id],stageSettings(s.type),changed,true);
    }
  }
  const close=()=>{if(discard()){dirty=false;dialog.close()}};
  select("section").replaceChildren(...Object.entries(sections).map(([v,name])=>new Option(name,v)));
  select("section").onchange=()=>{const next=select("section").value as Section;if(discard())action(()=>load(next,next==="task"?activeId()??"":""));else select("section").value=section};
  select("entity").onchange=()=>{const next=select("entity").value;if(discard())action(()=>load(section,next));else select("entity").value=id};
  byId("settingsClose").onclick=close;dialog.oncancel=e=>{e.preventDefault();close()};
  byId("resetSettings").onclick=()=>{if(discard())action(()=>load(section,id))};
  byId("previewBtn").onclick=()=>action(async()=>{preview(byId("preview"),await api.resolvePlan(draft as unknown as TaskConfig))});
  async function stopAffected(ids:string[]){
    const active:Task[]=[];
    for(const taskId of ids){
      const {task}=await api.query({type:"task",id:taskId});if(task.status==="running")active.push(task);
    }
    if(active.length && !confirm("Для сохранения остановить задачи?\n"+active.map(t=>t.title).join("\n")))return false;
    for(const task of active){
      const result=await send(task.revision,{type:"stopTask",taskId:task.id});
      if(section==="task" && task.id===id)rev=result.revision;
    }
    return true;
  }
  byId<HTMLFormElement>("settingsForm").onsubmit=e=>{e.preventDefault();action(async()=>{
    if(section==="task"){
      const {task}=await api.query({type:"task",id});
      if(task.revision!==rev)throw new Error("Задача изменилась. Загрузите актуальные настройки.");
      if(!await stopAffected([id]))return;
      await send(rev,{type:"setTaskConfig",taskId:id,config:draft as unknown as TaskConfig})}
    else{
      const entity={kind:section,value:draft} as Entity;
      const edit:CatalogEdit=creating?{action:"create",payload:entity}:{action:"update",payload:{id,entity}};
      const affected=await api.query({type:"catalogImpact",expectedRevision:rev,edit});
      if(!await stopAffected(affected))return;
      await send(rev,{type:"saveCatalogEntity",edit});
    }
    dirty=false;await refresh();await load(section,id);await afterSave();
  })};
  return {
    open:async(s:Section="project",objectId="")=>{await refresh();await load(s,objectId);dialog.showModal()},
    dispose:()=>dialog.close(),discard,
  };
}
