use crate::domain::types::AppError;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const FRAME_BYTES: usize = 256 * 1024;
pub const EVENT_CAPACITY: usize = 16;
pub const GRACE_MS: u64 = 500;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnSpec {
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub input: String,
    pub timeout_ms: u64,
    #[serde(default)]
    pub sandbox: Option<super::sandbox::SandboxSpec>,
    pub full_containment: bool,
    #[serde(default)]
    pub repository_locks: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker_socket: Option<PathBuf>,
    pub tool_baseline: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExecutionEvent {
    Output {
        text: String,
    },
    Finished {
        ok: bool,
    },
    Usage {
        usage: crate::domain::budget::UsageDelta,
    },
}

#[derive(Default, Debug)]
pub struct AttemptTranscript {
    pub result: Option<bool>,
    pub usage: crate::domain::budget::UsageDelta,
    pub stderr_bytes: u64,
    pub stdout_bytes: u64,
    pub baseline: Option<String>,
}
#[derive(Debug)]
pub struct ExitReport {
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub transcript: AttemptTranscript,
}
pub fn error(code: &str, msg: &str) -> AppError {
    AppError::new(code, "execution", msg)
}
