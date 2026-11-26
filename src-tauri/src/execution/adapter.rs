use super::protocol::*;
use crate::domain::types::{AppError, Connection};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct AdapterCapabilities {
    pub fresh_session: bool,
    pub actual_version: bool,
    pub usage: bool,
    pub strict_budget: bool,
    pub native_delegation_off: bool,
    pub broker: bool,
    pub tool_policy: bool,
}
impl AdapterCapabilities {
    pub fn confirms(&self, name: &str) -> bool {
        match name {
            "freshSession" | "fresh_session" => self.fresh_session,
            "actualVersion" | "actual_version" => self.actual_version,
            "usage" => self.usage,
            "strictBudget" | "strict_budget" => self.strict_budget,
            "nativeDelegationOff" | "native_delegation_off" => self.native_delegation_off,
            "broker" => self.broker,
            "toolPolicy" | "tool_policy" => self.tool_policy,
            _ => false,
        }
    }
}
pub struct AttemptInput {
    pub profile: Connection,
    pub prompt: String,
    pub cwd: std::path::PathBuf,
    pub timeout_ms: u64,
}
pub trait Adapter: Send + Sync {
    fn probe(&self, profile: &Connection) -> AdapterCapabilities;
    fn prepare(&self, input: &AttemptInput) -> Result<SpawnSpec, AppError>;
    fn decode(&self, frame: &[u8]) -> Result<Vec<ExecutionEvent>, AppError>;
}
