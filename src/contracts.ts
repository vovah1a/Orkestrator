export type EventCursor = { generation: string; sequence: number };
export type Page<T> = { items: T[]; nextCursor: string | null };
export type Task = { id: string; title: string; revision: number; status: string; archived: boolean; projectId?: string | null; workflowId?: string | null; modeId?: string | null; updatedMs?: number };
export type Message = { id: string; body: string; role: string; createdMs: number };
export type WorkspaceEvent = EventCursor & {
  taskId: string | null; kind: string; payload: { revision: number; id: string };
};
export type Settings = {
  connectionId?: string; fallbackConnectionIds?: string[]; effort?: string; instructions?: string;
  contextTokens?: number; responseTokens?: number; timeoutMinutes?: number; maxAttempts?: number;
  maxCycles?: number; maxSubagents?: number; durationMinutes?: number; parallelism?: number;
  tokenBudget?: number | null; checks?: "minimal" | "standard" | "extended" | "strict";
  unknownUsage?: "continue" | "stop"; budgetControl?: "normal" | "strict"; cache?: boolean; compressContext?: boolean;
};
export type TaskConfig = {
  projectId: string; workflowId: string; modeId: string;
  overrides: Settings & { stages?: Record<string, Settings> };
};
export type TaskCommand =
  | {type:"prepareClose"|"cancelClose"}
  | {type:"decideArtifact";taskId:string;decision:{versionId:string;digest:string;kind:"approve"|"return";comment:string}}
  | {type:"setTaskConfig";taskId:string;config:TaskConfig}
  | {type:"setTheme";theme:string}
  | {type:"saveCatalogEntity";edit:CatalogEdit}
  | { type: "attachFile"; taskId: string; selectedFileHandle: string }
  | { type: "startTask" | "stopTask" | "resumeTask"; taskId: string }
  | { type: "createTask"; title: string; description: string; config: TaskConfig | null }
  | { type: "appendMessage" | "saveDraft"; taskId: string; body: string }
  | { type: "archiveTask"; taskId: string; archived: boolean };
export type CommandEnvelope = {
  generation: string; requestId: string; expectedRevision: number; command: TaskCommand;
};
export type CommandResult = { artifact?: ArtifactRef; id: string; revision: number; sequence: number };
export type Snapshot = { tasks: Page<Task>; cursor: EventCursor };
export type Version={id:string;kind:string;ordinal:number;digest:string;decision:string|null};
export type UsageDimension="model"|"chat"|"workflow"|"stage";
export type UsageTotals={sessions:number;incomplete:number;unknownCache:number;input:string|null;output:string|null;cache:string|null;total:string|null};
export type UsageFilters=Partial<Record<UsageDimension,string>>;
export type UsageReport={
  summary:UsageTotals; groups:{id:string;name:string;totals:UsageTotals}[];
  details:{id:string;ordinal:number;status:string;parent:string|null;snapshot:Record<string,string>;totals:UsageTotals}[];
  moreGroups:boolean;moreDetails:boolean
};
export type Query =
  | {type:"usageReport";filters:UsageFilters;groupBy:UsageDimension;groupPage:number;detailPage:number}
  | {type:"catalogImpact";edit:CatalogEdit;expectedRevision:number}
  | {type:"executionState";taskId:string} | {type:"activeTasks"}
  | {type:"evidence";taskId:string;before:number|null}
  | {type:"history";before:number|null;search:string;project:string|null;status:string|null;fromMs:number|null;toMs:number|null}
  | {type:"theme"}
  | { type: "snapshot" } | { type: "task"; id: string }
  | { type: "tasks"; before: number | null; archived: boolean; includeCompleted?: boolean }
  | { type: "messages"; taskId: string; before: number | null } | { type: "events"; after: EventCursor };
export type QueryResult =
  | {type:"usageReport";value:UsageReport}
  | {type:"catalogImpact";value:string[]}
  | {type:"executionState";value:{reason:string|null;stage:string|null;decisionTarget:Pick<Version,"id"|"digest">|null}} | {type:"activeTasks";value:string[]}
  | {type:"evidence";value:Page<Version>} | {type:"history";value:Page<Task>}
  | {type:"theme";value:{theme:string;revision:number}}
  | { type: "snapshot"; value: Snapshot } | { type: "tasks"; value: Page<Task> }
  | { type: "task"; value: {task: Task; draft: string; config: TaskConfig | null} }
  | { type: "messages"; value: Page<Message> } | { type: "events"; value: WorkspaceEvent[] };

export type ArtifactRef = { digest: string; sizeBytes: number };
export type AppError = { code: string; message: string; field: string; currentRevision?: number };

export type Policy = {
  allowedConnectionIds: string[] | null; allowedModelIds: string[] | null; allowedKinds: string[] | null;
  externalNetwork: boolean; readFiles: boolean; writeFiles: boolean; commands: boolean; tools: boolean;
  allowedTools: string[] | null; allowedFolders: string[] | null; protectedFolders: string[];
  requireApproval: boolean; unknownUsage: "stop" | "continue";
} & Partial<Record<"tokenBudget" | "contextTokens" | "responseTokens" | "maxAttempts" | "maxCycles" | "maxSubagents" | "timeoutMinutes" | "durationMinutes" | "parallelism", number | null>>;
export type Named = { id: string; name: string };
export type Project = Named & { description: string; folder: string | null; defaults: Settings; policy: Policy };
export type Stage = Named & {
  type: "model" | "manual" | "tool"; successRoute: string; errorRoute: string; settings: Settings;
  access?: { externalNetwork: boolean; command: boolean; readPaths: string[]; writePaths: string[] };
  inputs?: string; output?: string; role?: string | null; requiredCapabilities?: string[]; approval?: boolean; tool?: string;
};
export type Workflow = Named & { defaults: Settings; retiredStageIds?: string[]; stages: Stage[] };
export type Connection = Named & {
  kind: "cli" | "api" | "local"; modelId: string; enabled: boolean; network: "external" | "offline" | "unknown";
  contextLimit: number | null; capabilities: string[]; parameters: Record<string, unknown>; secretRef: string | null;
  versionControl?: "normal" | "strict"; expectedVersion?: string | null; cliAlias?: string | null;
  command?: string | null; endpoint?: string | null; transport?: string | null; adapter?: string | null; args?: string[]; envRefs?: string[];
};
export type Mode = Named & { defaults: Settings };
export type Catalog = { projects: Project[]; modes: Mode[]; workflows: Workflow[]; connections: Connection[]; global: Settings };
export type Entity = {kind:"project";value:Project} | {kind:"connection";value:Connection} | {kind:"workflow";value:Workflow}
  | {kind:"mode";value:Mode} | {kind:"global";value:Settings};
export type CatalogEdit = {action:"create";payload:Entity} | {action:"update";payload:{id:string;entity:Entity}}
  | {action:"delete";payload:{collection:"project"|"workflow"|"connection";id:string}};
export type EffectivePlan = {
  runnable: boolean; settings: Settings; sources: Record<string,string>; policy: Policy;
  stages: {stage:Stage;settings:Settings;sources:Record<string,string>;connections:Connection[]}[];
  clamps: {path:string;from:unknown;to:number;source:string;previousSource:string}[];errors:AppError[];
};
