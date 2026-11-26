use serde::{Deserialize, Deserializer, Serialize};
use std::num::NonZeroU64;

fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

// Missing means inherit. An explicit null clears the inherited ceiling.
fn present_budget<'de, D>(d: D) -> Result<Option<Option<u64>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<u64>::deserialize(d).map(Some)
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Settings {
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub fallback_connection_ids: Option<Vec<String>>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<NonZeroU64>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub response_tokens: Option<NonZeroU64>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<NonZeroU64>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<NonZeroU64>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub max_cycles: Option<u64>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub max_subagents: Option<u64>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub duration_minutes: Option<NonZeroU64>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub parallelism: Option<NonZeroU64>,
    #[serde(
        deserialize_with = "present_budget",
        skip_serializing_if = "Option::is_none"
    )]
    pub token_budget: Option<Option<u64>>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub unknown_usage: Option<UnknownUsage>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub cache: Option<bool>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub compress_context: Option<bool>,
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub budget_control: Option<Control>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Checks {
    Minimal,
    Standard,
    Extended,
    Strict,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UnknownUsage {
    Continue,
    Stop,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum Control {
    #[default]
    Normal,
    Strict,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Catalog {
    pub projects: Vec<Project>,
    pub connections: Vec<Connection>,
    pub workflows: Vec<super::workflow::Workflow>,
    pub modes: Vec<Mode>,
    pub global: Settings,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub description: String,
    pub folder: Option<String>,
    pub defaults: Settings,
    pub policy: ProjectPolicy,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mode {
    pub id: String,
    pub name: String,
    pub defaults: Settings,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectPolicy {
    pub allowed_connection_ids: Option<Vec<String>>,
    pub allowed_model_ids: Option<Vec<String>>,
    pub allowed_kinds: Option<Vec<String>>,
    pub external_network: bool,
    pub read_files: bool,
    pub write_files: bool,
    pub commands: bool,
    pub tools: bool,
    pub allowed_tools: Option<Vec<String>>,
    pub allowed_folders: Option<Vec<String>>,
    pub protected_folders: Vec<String>,
    pub require_approval: bool,
    pub unknown_usage: UnknownUsage,
    pub token_budget: Option<u64>,
    pub context_tokens: Option<NonZeroU64>,
    pub response_tokens: Option<NonZeroU64>,
    pub max_attempts: Option<NonZeroU64>,
    pub max_cycles: Option<u64>,
    pub max_subagents: Option<u64>,
    pub timeout_minutes: Option<NonZeroU64>,
    pub duration_minutes: Option<NonZeroU64>,
    pub parallelism: Option<NonZeroU64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub model_id: String,
    #[serde(default)]
    pub version_control: Control,
    pub expected_version: Option<String>,
    pub cli_alias: Option<String>,
    pub enabled: bool,
    pub network: String,
    pub context_limit: Option<NonZeroU64>,
    pub capabilities: Vec<String>,
    pub parameters: serde_json::Map<String, serde_json::Value>,
    pub secret_ref: Option<String>,
    pub command: Option<String>,
    pub endpoint: Option<String>,
    pub adapter: Option<String>,
    pub transport: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env_refs: Vec<String>,
}

pub type Sources = std::collections::BTreeMap<String, String>;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Overrides {
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub stages: std::collections::BTreeMap<String, Settings>,
    #[serde(flatten)]
    pub settings: Settings,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskConfig {
    pub project_id: String,
    pub workflow_id: String,
    pub mode_id: String,
    #[serde(default)]
    pub overrides: Overrides,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppError {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_revision: Option<i64>,
    pub code: String,
    pub message: String,
    pub field: String,
}
impl AppError {
    pub fn new(code: &str, field: &str, message: &str) -> Self {
        Self {
            current_revision: None,
            code: code.into(),
            field: field.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Clamp {
    pub path: String,
    pub from: serde_json::Value,
    pub to: u64,
    pub source: String,
    pub previous_source: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct EffectiveStage {
    pub stage: super::workflow::Stage,
    pub settings: Settings,
    pub sources: Sources,
    pub connections: Vec<Connection>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct EffectivePlan {
    pub runnable: bool,
    pub settings: Settings,
    pub sources: Sources,
    pub policy: ProjectPolicy,
    pub stages: Vec<EffectiveStage>,
    pub clamps: Vec<Clamp>,
    pub errors: Vec<AppError>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArtifactRef {
    pub digest: String,
    pub size_bytes: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}
