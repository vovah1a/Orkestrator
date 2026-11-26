import type { EffectivePlan,Message } from "../contracts";
import {element} from "./board";
export function messages(root:HTMLElement,items:Message[]){
  root.replaceChildren();
  for (const item of [...items].reverse()) {
    const line=element("article","","message");
    line.append(element("strong",item.role==="user"?"Вы":item.role),element("p",item.body,"message-body"));root.append(line);
  }
  if (!items.length)root.append(element("p","Сообщений пока нет","desk-empty"));
  root.scrollTop=root.scrollHeight;
}
export function stages(root:HTMLElement,plan:EffectivePlan|null){
  root.replaceChildren();
  if(!plan){root.append(element("p","Процесс не назначен"));return}
  for (const error of plan.errors) root.append(element("p",error.message,"status-error"));
  for(const {stage,settings,sources} of plan.stages){
    const d=element("details");
    d.append(element("summary",stage.name),element("p",stage.type==="model"?"Модельный этап":stage.type==="manual"?"Ручной этап":"Инструментальный этап"));
    const list=element("dl");
    for (const [k,v] of Object.entries(settings)){list.append(element("dt",k),element("dd",String(v)+" · "+sources[k]));}
    d.append(list); root.append(d);
  }
}
