use crate::domain::types::Page;
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventCursor {
    pub generation: String,
    pub sequence: i64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Query {
    UsageReport {
        filters: super::super::domain::usage::Filters,
        group_by: crate::domain::usage::GroupBy,
        group_page: u32,
        detail_page: u32,
    },
    CatalogImpact {
        edit: Box<crate::domain::catalog::CatalogEdit>,
        expected_revision: i64,
    },
    ExecutionState {
        task_id: String,
    },
    ActiveTasks,
    CatalogSnapshot,
    Evidence {
        task_id: String,
        before: Option<i64>,
    },
    History {
        before: Option<i64>,
        search: String,
        project: Option<String>,
        status: Option<String>,
        from_ms: Option<i64>,
        to_ms: Option<i64>,
    },
    ReferencedObject {
        digest: String,
    },
    Theme,
    Catalog,
    ResolvePlan {
        config: crate::domain::types::TaskConfig,
    },
    Task {
        id: String,
    },
    Tasks {
        before: Option<i64>,
        archived: bool,
        #[serde(default)]
        include_completed: bool,
    },
    Events {
        after: EventCursor,
    },
    Messages {
        task_id: String,
        before: Option<i64>,
    },
    Snapshot,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub sequence: i64,
    pub generation: String,
    pub task_id: Option<String>,
    pub kind: String,
    pub payload: serde_json::Value,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    pub body: String,
    pub role: String,
    pub created_ms: i64,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub title: String,
    pub revision: i64,
    pub status: String,
    pub archived: bool,
    pub project_id: Option<String>,
    pub workflow_id: Option<String>,
    pub mode_id: Option<String>,
    pub updated_ms: i64,
}
#[derive(Debug, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
pub enum QueryResult {
    UsageReport(crate::domain::usage::Report),
    CatalogImpact(Vec<String>),
    ExecutionState {
        #[serde(rename = "decisionTarget")]
        decision_target: Option<crate::storage::VersionRef>,
        reason: Option<String>,
        stage: Option<String>,
    },
    ActiveTasks(Vec<String>),
    CatalogSnapshot {
        catalog: crate::domain::types::Catalog,
        revisions: std::collections::BTreeMap<String, i64>,
    },
    Evidence(Page<Version>),
    History(Page<Task>),
    ReferencedObject(crate::domain::types::ArtifactRef),
    Theme {
        theme: String,
        revision: i64,
    },
    Catalog(crate::domain::types::Catalog),
    Plan(crate::domain::types::EffectivePlan),
    Task {
        task: Task,
        draft: String,
        config: Option<crate::domain::types::TaskConfig>,
    },
    Tasks(Page<Task>),
    Events(Vec<Event>),
    Messages(Page<Message>),
    Snapshot {
        cursor: EventCursor,
        tasks: Page<Task>,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub id: String,
    pub kind: String,
    pub ordinal: i64,
    pub digest: String,
    pub decision: Option<String>,
}
