import type * as ipc from "../ipc";
export function mountTransfer(api:typeof ipc,flush:()=>Promise<void>){
  const status=document.getElementById("transferStatus")!;
  const start=document.getElementById("exportBtn") as HTMLButtonElement;
  const cancel=document.getElementById("transferCancel") as HTMLButtonElement;
  const el=(id:string)=>document.getElementById(id)!;
  const load=el("importBtn") as HTMLButtonElement,apply=el("importApply") as HTMLButtonElement;
  const confirm=el("importConfirm") as HTMLInputElement,preview=el("importPreview");
  const discard=el("importDiscard") as HTMLButtonElement;
  let digest:string|null=null;
  const busy=(b:boolean)=>{start.disabled=b;load.disabled=b;discard.disabled=b;confirm.disabled=b;cancel.hidden=!b;apply.disabled=b||!digest||!confirm.checked};
  const clear=()=>{digest=null;confirm.checked=false;apply.disabled=true;preview.hidden=true;el("importMapping").replaceChildren()};
  const describe=(e:unknown)=>typeof e==="object" && e && "message" in e?String(e.message):String(e);
  start.onclick=async()=>{
    if(start.disabled)return;
    busy(true);status.textContent="Подготовка снимка…";
    try{
      await flush();
      const report=await api.exportWorkspace(n=>{status.textContent="Записано байт · "+n;});
      status.textContent=report?
        "Архив сохранён. Задач "+report.tasks+", файлов объектов "+report.objects+". Рабочие папки · "+(report.externalProjects.join(", ")||"нет")+". CLI · "+(report.requiredCli.join(", ")||"нет"):
        "Выбор файла отменён";
    }catch(e){status.textContent=describe(e);}
    finally{busy(false);}
  };
  load.onclick=async()=>{
    if(load.disabled)return;
    busy(true);clear();status.textContent="Проверка архива…";
    try{
      await flush();const p=await api.prepareArchiveImport();
      if(!p){status.textContent="Выбор файла отменён";return}
      digest=p.digest;preview.hidden=false;
      el("importCounts").textContent="Задач "+p.tasks+" · объектов "+p.objects+" · CLI "+(p.requiredCli.join(", ")||"нет");
      el("importMapping").replaceChildren(...p.projects.map(project=>{
        const label=document.createElement("label"),input=document.createElement("input");
        label.textContent=project.name+" · "+project.folder;
        input.dataset.project=project.id;input.placeholder="Новая папка проекта (при переезде)";
        label.append(input);return label;
      }));status.textContent="Архив проверен. После восстановления проверьте подключения CLI.";
    }catch(e){status.textContent=describe(e);}finally{busy(false)}
  };
  confirm.onchange=()=>{apply.disabled=start.disabled||!digest||!confirm.checked};
  discard.onclick=async()=>{
    if(discard.disabled)return;
    busy(true);
    try{await api.discardArchiveImport();clear();status.textContent="Импорт отменён"}
    catch(e){status.textContent=describe(e)}finally{busy(false)}
  };
  apply.onclick=async()=>{
    if(apply.disabled||!digest||!confirm.checked)return;
    busy(true);status.textContent="Резервное копирование и восстановление…";
    const mapping:Record<string,string>={};
    for(const input of Array.from(el("importMapping").querySelectorAll("input"))){
      if(input.value.trim())mapping[input.dataset.project!]=input.value.trim();
    }
    try{
      await flush();
      const result=await api.confirmArchiveImport(digest,mapping);
      sessionStorage.setItem("restoredBackup",result.backup);location.reload();
    }catch(e){clear();status.textContent=describe(e);if(e&&typeof e==="object"&&"code" in e&&e.code==="activation_rollback")location.reload();}
    finally{busy(false)}
  };
  const backup=sessionStorage.getItem("restoredBackup");
  if(backup){sessionStorage.removeItem("restoredBackup");el("summary").insertAdjacentElement("afterend",Object.assign(document.createElement("p"),{textContent:"Пространство восстановлено. Резервная копия · "+backup}));}
  cancel.onclick=()=>{void api.cancelTransfer().catch(e=>{status.textContent=describe(e);});};
}
