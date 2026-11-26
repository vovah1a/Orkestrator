use crate::{
    domain::types::{AppError, Connection, Control},
    execution::{adapter::*, protocol::*},
};
use serde_json::Value;
use std::path::PathBuf;
pub struct Kimi;
pub const VERSION: &str = "2.6.3";
pub const MODEL: &str = "kimi-for-coding";
pub const ALIAS: &str = "kimi-code/kimi-for-coding";
pub fn binary() -> Option<PathBuf> {
    let local =
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".kimi-code/bin/kimi"));
    local
        .into_iter()
        .chain([
            PathBuf::from("/usr/local/bin/kimi"),
            PathBuf::from("/usr/bin/kimi"),
        ])
        .find(|p| p.is_file())
}
pub fn auth_path() -> Option<PathBuf> {
    let root = std::env::var_os("KIMI_CODE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".kimi-code")))?;
    Some(root.join("credentials/kimi-code.json"))
}
pub fn profile_supported(p: &Connection) -> bool {
    super::basic_profile(p, "kimi")
        && matches!(p.model_id.as_str(), MODEL | ALIAS)
        && p.cli_alias.as_deref().is_none_or(|alias| alias == ALIAS)
}
pub fn capabilities() -> AdapterCapabilities {
    AdapterCapabilities {
        fresh_session: true,
        native_delegation_off: true,
        ..Default::default()
    }
}
impl Adapter for Kimi {
    fn probe(&self, p: &Connection) -> AdapterCapabilities {
        if profile_supported(p)
            && binary().is_some_and(|path| super::verified_version(&path, VERSION))
        {
            capabilities()
        } else {
            Default::default()
        }
    }
    fn prepare(&self, i: &AttemptInput) -> Result<SpawnSpec, AppError> {
        if !profile_supported(&i.profile) {
            return Err(error(
                "unsupported_profile",
                "Профиль Kimi не поддерживается",
            ));
        }
        if matches!(i.profile.version_control, Control::Strict) {
            return Err(error(
                "version_unverified",
                "Kimi не подтверждает снимок модели",
            ));
        }
        let exe =
            binary().ok_or_else(|| error("technical_unavailable", "Kimi Code отсутствует"))?;
        let args = [
            "--agent-file",
            "/run/ork/stage-agent.md",
            "--skills-dir",
            "/run/ork/skills",
            "--model",
            ALIAS,
            "--output-format",
            "stream-json",
            "-p",
            &i.prompt,
        ]
        .map(String::from)
        .to_vec();
        Ok(SpawnSpec {
            executable: exe,
            args,
            cwd: i.cwd.clone(),
            input: String::new(),
            timeout_ms: i.timeout_ms,
            sandbox: None,
            full_containment: true,
            repository_locks: Vec::new(),
            broker_socket: None,
            tool_baseline: None,
        })
    }
    fn decode(&self, frame: &[u8]) -> Result<Vec<ExecutionEvent>, AppError> {
        let invalid = || error("protocol", "Некорректное событие Kimi Code");
        let v: Value = serde_json::from_slice(frame).map_err(|_| invalid())?;
        match (v["role"].as_str(), v["type"].as_str()) {
            (Some("meta"), Some("system.version")) if v["version"] == VERSION => Ok(vec![]),
            (Some("assistant"), _) if v["tool_calls"].is_null() => {
                Ok(vec![ExecutionEvent::Output {
                    text: v["content"].as_str().ok_or_else(invalid)?.into(),
                }])
            }
            (Some("meta"), Some("session.resume_hint"))
                if v["session_id"].as_str().is_some_and(|s| !s.is_empty()) =>
            {
                Ok(vec![ExecutionEvent::Finished { ok: true }])
            }
            (Some("meta"), Some("turn.step.retrying")) => Err(error(
                "unknown",
                "Kimi сообщил о внутренней повторной попытке",
            )),
            (Some("tool" | "assistant"), _) | (Some("meta"), Some("approval.request")) => Err(
                error("policy", "Запрос инструмента или подтверждения не разрешён"),
            ),
            _ => Err(invalid()),
        }
    }
}
