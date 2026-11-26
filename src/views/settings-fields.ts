import {element} from "./board";

export type Draft = Record<string, unknown>;
export type FieldType = "text"|"int"|"bool"|"list"|"json"|"nullableText"|"nullableList"|"nullableInt"|readonly string[];
export type Definition = [key:string,label:string,type:FieldType];

export const settingsFields:Definition[]=[
  ["connectionId","Основное подключение","text"],["fallbackConnectionIds","Резервные подключения по порядку","list"],
  ["effort","Усилие","text"],["instructions","Инструкции","text"],["contextTokens","Контекст, токены","int"],
  ["responseTokens","Ответ, токены","int"],["timeoutMinutes","Таймаут, мин","int"],["maxAttempts","Попытки","int"],
  ["maxCycles","Возвраты","int"],["maxSubagents","Максимум субагентов","int"],["durationMinutes","Общая длительность, мин","int"],
  ["parallelism","Параллельность","int"],["tokenBudget","Бюджет токенов","nullableInt"],["checks","Проверки",["minimal","standard","extended","strict"]],
  ["unknownUsage","Неизвестный расход",["stop","continue"]],["cache","Кэш","bool"],["compressContext","Сжатие контекста","bool"],
  ["budgetControl","Контроль бюджета",["normal","strict"]]
];
export const policyFields:Definition[]=[
  ["allowedConnectionIds","Разрешённые подключения","nullableList"],["allowedModelIds","Разрешённые модели","nullableList"],
  ["allowedKinds","Виды подключений","nullableList"],["externalNetwork","Внешняя сеть","bool"],["readFiles","Чтение файлов","bool"],
  ["writeFiles","Запись файлов","bool"],["commands","Команды","bool"],["tools","Инструменты","bool"],["allowedTools","Разрешённые инструменты","nullableList"],
  ["allowedFolders","Разрешённые каталоги","nullableList"],["protectedFolders","Защищённые каталоги","list"],["requireApproval","Обязательное утверждение","bool"],
  ["unknownUsage","При неизвестном расходе",["continue","stop"]],...settingsFields.filter(([, ,t])=>t==="int"||t==="nullableInt").map(([k,l]):Definition=>[k,"Потолок · "+l,"nullableInt"])
];
export function stageSettings(type:unknown):Definition[]{
  return settingsFields.filter(([k])=>["instructions","timeoutMinutes"].includes(k) || (k==="maxAttempts"&&type!=="manual") ||
    (type==="model"&&["connectionId","fallbackConnectionIds","effort","contextTokens","responseTokens","cache","compressContext","maxSubagents"].includes(k)));
}
export function group(root:HTMLElement,label:string){
  const section=element("fieldset");section.append(element("legend",label));root.append(section);return section;
}

export function fields(root:HTMLElement,obj:Draft,defs:Definition[],changed:()=>void,inherited=false){
  for(const [key,label,type] of defs){
    const wrap=element("div","","setting-field");const row=element("label");
    const value=obj[key], absent=value===undefined;
    let input:HTMLInputElement|HTMLSelectElement|HTMLTextAreaElement;
    if(Array.isArray(type)){
      const s=element("select");for(const option of type)s.add(new Option(option,option));s.value=String(value??type[0]);input=s;
    }else if(type==="list"||type==="json"||type==="nullableList"||key==="instructions"||key==="description"){
      const area=element("textarea");area.rows=type==="json"?4:2;
      area.value=type==="json"?JSON.stringify(value??{},null,2):Array.isArray(value)?value.join("\n"):String(value??"");input=area;
    }else{
      const i=element("input");i.type=type==="bool"?"checkbox":type==="int"||type==="nullableInt"?"number":"text";
      if(i.type==="number"){i.min="0";i.step="1"}
      if(i.type==="checkbox")i.checked=value===true;else i.value=String(value??"");
      input=i;
    }
    input.dataset.field=key;
    const inherit=element("input");inherit.type="checkbox";inherit.checked=!absent;
    const limited=element("input");limited.type="checkbox";limited.checked=value!=null;
    function save(){
      changed();
      input.disabled=(inherited&&!inherit.checked)||(type==="nullableList"&&!limited.checked);
      if(inherited&&!inherit.checked){delete obj[key];return}
      if(type==="nullableList"&&!limited.checked){obj[key]=null;return}
      if(type==="bool")obj[key]=(input as HTMLInputElement).checked;
      else if(type==="int"||type==="nullableInt")obj[key]=input.value===""?(type==="nullableInt"?null:""):Number(input.value);
      else if(type==="list"||type==="nullableList")obj[key]=input.value===""?[]:input.value.split("\n");
      else if(type==="json"){
        try{obj[key]=JSON.parse(input.value);input.setCustomValidity("")}catch{input.setCustomValidity("Нужен корректный JSON")}
      }else if(type==="nullableText")obj[key]=input.value.trim()||null;
      else obj[key]=input.value;
    }
    if(inherited){
      const toggle=element("label","Переопределить ");toggle.append(inherit);wrap.append(toggle);
      inherit.setAttribute("aria-label","Переопределить · "+label);inherit.onchange=save;
    }
    if(type==="nullableList"){
      const toggle=element("label","Ограничить список ");toggle.append(limited);wrap.append(toggle);limited.onchange=save;
    }
    input.disabled=(inherited&&absent)||(type==="nullableList"&&!limited.checked);
    row.append(element("span",label),input);wrap.append(row);root.append(wrap);
    input.oninput=save;
  }
}
