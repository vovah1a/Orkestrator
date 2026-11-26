import { Channel, invoke } from "@tauri-apps/api/core";
import type { CommandEnvelope, CommandResult, EventCursor, Query, QueryResult } from "./contracts";

export const dispatch = (envelope: CommandEnvelope) =>
  invoke<CommandResult>("workspace_dispatch", { envelope });

type ResponseValues = { [R in QueryResult as R["type"]]: R["value"] };
export async function query<T extends Query>(query: T): Promise<ResponseValues[T["type"]]> {
  const reply = await invoke<{ type: string; value: ResponseValues[T["type"]] }>("workspace_query", { query });
  if (reply.type !== query.type) throw new Error("Неожиданный тип ответа");
  return reply.value;
}

export function subscribe(after: EventCursor | null, wake: (cursor: EventCursor) => void) {
  const channel = new Channel<EventCursor>();
  channel.onmessage = wake;
  return invoke<QueryResult>("subscribe", { after, channel });
}

export const readArtifact = (digest: string, offset: number, length: number) =>
  invoke<number[]>("read_artifact", { digest, offset, length });

export const getCatalog = async () =>
  (await invoke<{type: "catalog"; value: import("./contracts").Catalog}>("workspace_query", {query: {type: "catalog"}})).value;

export const resolvePlan = async (config: import("./contracts").TaskConfig) =>
  (await invoke<{type: "plan"; value: import("./contracts").EffectivePlan}>("workspace_query", {query: {type: "resolvePlan",config}})).value;

export const catalogSnapshot = async () =>
  (await invoke<{value:{catalog:import("./contracts").Catalog;revisions:Record<string,number>}}>("workspace_query",{query:{type:"catalogSnapshot"}})).value;

export const probeConnection = (id:string) =>
  invoke<{cliVersion:string|null; modelVerified:boolean}>("probe_connection",{id});

export function exportWorkspace(update:(bytes:string)=>void){
  const progress=new Channel<string>();progress.onmessage=update;
  return invoke<{tasks:number;objects:number;externalProjects:string[];requiredCli:string[]}|null>("export_workspace",{progress});
}
export const cancelTransfer=()=>invoke<void>("cancel_transfer");

type ImportPreview={digest:string;tasks:number;objects:number;projects:{id:string;name:string;folder:string}[];requiredCli:string[]};
export const prepareArchiveImport=()=>invoke<ImportPreview|null>("prepare_archive_import");
export const confirmArchiveImport=(digest:string,mapping:Record<string,string>)=>
  invoke<{backup:string;generation:string}>("confirm_archive_import",{digest,mapping,accepted:true});
export const discardArchiveImport=()=>invoke<void>("discard_archive_import");
