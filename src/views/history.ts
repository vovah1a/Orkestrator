import type { Catalog,Task } from "../contracts";
import { card,element } from "./board";
export function history(root:HTMLElement,items:Task[],c:Catalog,open:(id:string)=>void){
  root.replaceChildren();
  for(const t of items){
    root.append(card(t,c,null,open));
  }
  if(!root.childElementCount)root.append(element("p","По этим условиям задач нет"));
}
