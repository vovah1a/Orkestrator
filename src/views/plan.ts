import type {EffectivePlan} from "../contracts";
import {element} from "./board";
export function preview(root:HTMLElement,plan:EffectivePlan){
  root.replaceChildren(element("h3",plan.runnable?"План допускает запуск":"План заблокирован"));
  if(plan.settings.tokenBudget!=null){
    const strict=plan.settings.budgetControl==="strict";
    root.append(element("p","Бюджет задачи · "+plan.settings.tokenBudget+" токенов. "+(strict?"Перед запуском требуется подтверждённый предел расхода каждой попытки.":"Активные попытки могут превысить остаток бюджета.")));
    root.append(element("p",plan.settings.unknownUsage==="stop"?"При неполном учёте следующий вызов блокируется.":"Следующий вызов допускается при неполном учёте."));
  }
  for(const e of plan.errors)root.append(element("p",e.field+" · "+e.message,"status-error"));
  for(const c of plan.clamps)root.append(element("p",c.path+" · "+JSON.stringify(c.from)+" → "+c.to+" ("+c.source+")"));
  for(const stage of plan.stages){
    const details=element("details");details.append(element("summary",stage.stage.name));
    const fields=element("dl");
    for(const [k,v] of Object.entries(stage.settings)){fields.append(element("dt",k),element("dd",JSON.stringify(v)+" · "+stage.sources[k]))}
    details.append(fields);root.append(details);
  }
}
