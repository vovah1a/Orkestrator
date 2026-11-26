use crate::domain::types::TaskConfig;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandEnvelope {
    pub request_id: String,
    pub generation: String,
    pub expected_revision: i64,
    pub command: Command,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Command {
    PrepareClose,
    CancelClose,
    SetTaskConfig {
        task_id: String,
        config: TaskConfig,
    },
    SetTheme {
        theme: String,
    },
    AttachFile {
        task_id: String,
        selected_file_handle: String,
    },
    DecideArtifact {
        task_id: String,
        decision: crate::domain::approvals::ArtifactDecision,
    },
    StartTask {
        task_id: String,
    },
    StopTask {
        task_id: String,
    },
    ResumeTask {
        task_id: String,
    },
    SaveCatalogEntity {
        edit: Box<crate::domain::catalog::CatalogEdit>,
    },
    CreateTask {
        title: String,
        description: String,
        config: Option<TaskConfig>,
    },
    AppendMessage {
        task_id: String,
        body: String,
    },
    SaveDraft {
        task_id: String,
        body: String,
    },
    ArchiveTask {
        task_id: String,
        archived: bool,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommandResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<crate::domain::types::ArtifactRef>,
    pub id: String,
    pub revision: i64,
    pub sequence: i64,
}
