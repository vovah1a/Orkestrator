use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Member {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub format: u32,
    pub schema: u32,
    pub app_version: String,
    pub generation: String,
    pub cursor: i64,
    pub created_ms: i64,
    pub counts: BTreeMap<String, i64>,
    pub external_projects: Vec<String>,
    pub required_cli: Vec<String>,
    pub files: Vec<Member>,
}
