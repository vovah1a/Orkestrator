use crate::{
    domain::types::{AppError, Connection, Control},
    execution::{adapter::*, protocol::*},
};
use serde_json::Value;
use std::path::PathBuf;

pub const VERSION: &str = "codex-cli 0.166.0-alpha.5.1";
pub struct Codex;

pub fn binary() -> Option<PathBuf> {
    [
        "/usr/lib/chatgpt/resources/codex",
        "/usr/bin/codex",
        "/usr/local/bin/codex",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
}
pub(crate) fn code_mode_host() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = binary()?.with_file_name("codex-code-mode-host");
    let meta = path.symlink_metadata().ok()?;
    (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some(path)
}
pub fn profile_supported(p: &Connection) -> bool {
    super::basic_profile(p, "codex")
}
pub fn capabilities() -> AdapterCapabilities {
    AdapterCapabilities {
        fresh_session: true,
        native_delegation_off: true,
        broker: code_mode_host().is_some(),
        usage: true,
        ..Default::default()
    }
}
impl Adapter for Codex {
    fn probe(&self, p: &Connection) -> AdapterCapabilities {
        if profile_supported(p)
            && binary().is_some_and(|exe| super::verified_version(&exe, VERSION))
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
                "Параметры профиля Codex не поддерживаются",
            ));
        }
        if matches!(i.profile.version_control, Control::Strict) {
            return Err(error(
                "version_unverified",
                "Поток Codex не подтверждает снимок модели",
            ));
        }
        let exe =
            binary().ok_or_else(|| error("technical_unavailable", "Codex CLI отсутствует"))?;
        let mut args: Vec<String> = [
            "exec",
            "--ignore-user-config",
            "--ignore-rules",
            "--ephemeral",
            "--skip-git-repo-check",
            "--json",
            "--sandbox",
            "read-only",
            "--model",
            i.profile
                .cli_alias
                .as_deref()
                .unwrap_or(&i.profile.model_id),
        ]
        .into_iter()
        .map(String::from)
        .collect();
        for feature in [
            "multi_agent",
            "multi_agent_v2",
            "plugins",
            "hooks",
            "apps",
            "computer_use",
            "shell_tool",
            "unified_exec",
            "skill_mcp_dependency_install",
        ] {
            args.extend(["--disable".into(), feature.into()]);
        }
        args.push("-".into());
        Ok(SpawnSpec {
            executable: exe,
            args,
            cwd: i.cwd.clone(),
            input: i.prompt.clone(),
            timeout_ms: i.timeout_ms,
            sandbox: None,
            full_containment: true,
            repository_locks: Vec::new(),
            broker_socket: None,
            tool_baseline: None,
        })
    }
    fn decode(&self, frame: &[u8]) -> Result<Vec<ExecutionEvent>, AppError> {
        let invalid = || error("protocol", "Некорректное событие Codex");
        let v: Value = serde_json::from_slice(frame).map_err(|_| invalid())?;
        match v["type"].as_str().ok_or_else(invalid)? {
            "thread.started" | "turn.started" | "item.started" | "item.updated" => Ok(Vec::new()),
            "item.completed"
                if v["item"]["type"] == "agent_message" && v["item"]["phase"] != "commentary" =>
            {
                Ok(vec![ExecutionEvent::Output {
                    text: v["item"]["text"].as_str().ok_or_else(invalid)?.into(),
                }])
            }
            "item.completed" => Ok(Vec::new()),
            "turn.completed" => {
                let u = &v["usage"];
                let usage = crate::domain::budget::UsageDelta {
                    input: u["input_tokens"].as_u64(),
                    output: u["output_tokens"].as_u64(),
                    cache: u["cached_input_tokens"].as_u64(),
                };
                Ok(vec![
                    ExecutionEvent::Usage { usage },
                    ExecutionEvent::Finished { ok: true },
                ])
            }
            "turn.failed" | "error" => {
                let code = match v["error"]["code"].as_str().or(v["code"].as_str()) {
                    Some("invalid_api_key" | "unauthorized" | "authentication_error") => "auth",
                    Some("rate_limit_exceeded" | "rate_limit_error") => "rate_limit",
                    Some("server_error" | "service_unavailable") => "technical_unavailable",
                    Some("timeout") => "timeout",
                    Some("policy_violation" | "permission_denied") => "policy",
                    None => {
                        let message = v["error"]["message"].as_str().or(v["message"].as_str());
                        match message {
                            Some(
                                "Your access token could not be refreshed because you have since logged out or signed in to another account. Please sign in again.",
                            ) => "auth",
                            Some("exceeded retry limit, last status: 429 Too Many Requests") => {
                                "rate_limit"
                            }
                            Some(m)
                                if m.starts_with("unexpected status 503 Service Unavailable: ") =>
                            {
                                "technical_unavailable"
                            }
                            Some(m) if m.starts_with("unexpected status 401 Unauthorized: ") => {
                                "auth"
                            }
                            _ => "unknown",
                        }
                    }
                    Some(_) => "unknown",
                };
                Err(error(code, "Codex сообщил об отказе"))
            }
            _ => Err(invalid()),
        }
    }
}
