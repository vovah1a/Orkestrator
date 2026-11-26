use super::protocol::{SpawnSpec, error};
use crate::domain::types::{AppError, ArtifactRef, EffectivePlan};
use crate::storage::objects::ObjectStore;
use serde::Deserialize;
use std::{
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    argv: Vec<String>,
    cwd: PathBuf,
    timeout: u64,
}
pub struct ToolInput {
    check: Check,
    baseline: String,
    workdir: PathBuf,
    stage_id: String,
}
impl ToolInput {
    pub fn from_artifact(
        objects: &ObjectStore,
        artifact: &ArtifactRef,
        baseline: &str,
        workdir: &Path,
        stage_id: &str,
    ) -> Result<Self, AppError> {
        if artifact.size_bytes > 65536
            || baseline.len() != 64
            || !baseline.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(error("tool_input", "Некорректный снимок входа"));
        }
        let mut buf = Vec::new();
        objects
            .read(artifact)?
            .take(65537)
            .read_to_end(&mut buf)
            .map_err(|_| error("tool_input", "Ошибка чтения входа"))?;
        Ok(Self {
            check: serde_json::from_slice(&buf)
                .map_err(|_| error("tool_input", "Ожидается argv, cwd и timeout"))?,
            baseline: baseline.into(),
            workdir: workdir.into(),
            stage_id: stage_id.into(),
        })
    }
}
pub struct ToolRegistry;
impl ToolRegistry {
    pub fn prepare(
        &self,
        tool: &str,
        input: &ToolInput,
        plan: &EffectivePlan,
    ) -> Result<super::admission::AdmittedAttempt, AppError> {
        if tool != "run_check" {
            return Err(error("unknown_tool", "Неизвестный инструмент"));
        }
        let p = &plan.policy;
        let stage = plan
            .stages
            .iter()
            .find(|s| s.stage.id == input.stage_id)
            .ok_or_else(|| error("tool_stage", "Этап отсутствует"))?;
        if !plan.runnable
            || !matches!(&stage.stage.kind,crate::domain::workflow::StageKind::Tool{tool:t} if t==tool)
            || !p.commands
            || !p.tools
            || p.allowed_tools
                .as_ref()
                .is_some_and(|ids| !ids.iter().any(|id| id == tool))
        {
            return Err(error("policy", "Проект запрещает инструмент или команду"));
        }
        let check = &input.check;
        let invalid = || error("tool_input", "Проверьте argv, рабочую папку и таймаут");
        if check
            .cwd
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        {
            return Err(invalid());
        }
        let sandbox = super::sandbox::build_sandbox(plan, &check.cwd)?;
        let cwd = check.cwd.canonicalize().map_err(|_| invalid())?;
        let workdir = input.workdir.canonicalize().map_err(|_| invalid())?;
        if !check.cwd.is_absolute()
            || !cwd.starts_with(&workdir)
            || check.timeout == 0
            || check.argv.is_empty()
        {
            return Err(invalid());
        }
        let exe = Path::new(&check.argv[0]);
        if !exe.is_absolute()
            || !exe.is_file()
            || !exe
                .canonicalize()
                .is_ok_and(|path| path.starts_with("/usr") || path.starts_with(&cwd))
        {
            return Err(invalid());
        }
        let max_secs = stage
            .settings
            .timeout_minutes
            .map_or(0, |v| v.get().saturating_mul(60));
        if check.timeout > max_secs {
            return Err(invalid());
        }
        Ok(super::admission::AdmittedAttempt {
            spec: SpawnSpec {
                executable: exe.canonicalize().map_err(|_| invalid())?,
                args: check.argv[1..].to_vec(),
                cwd,
                input: String::new(),
                timeout_ms: check.timeout.checked_mul(1000).ok_or_else(invalid)?,
                sandbox: Some(sandbox),
                full_containment: true,
                repository_locks: Vec::new(),
                broker_socket: None,
                tool_baseline: Some(input.baseline.clone()),
            },
        })
    }
}

impl ToolRegistry {
    /// Run the structured check from the approved harness inside the already
    /// admitted tester workspace. Project contents stay read-only for this child.
    pub(crate) fn required_check(
        &self,
        p: &crate::storage::PendingAttempt,
        argv: &[String],
        tree: &str,
        timeout_ms: u64,
    ) -> Result<super::admission::AdmittedAttempt, AppError> {
        if !p.check_allowed || argv.is_empty() || argv.len() > 128 || timeout_ms == 0 {
            return Err(error(
                "check_policy",
                "Обязательная проверка запрещена или не определена",
            ));
        }
        let exe = Path::new(&argv[0]);
        if !exe.is_absolute()
            || !exe.is_file()
            || !exe
                .canonicalize()
                .is_ok_and(|path| path.starts_with("/usr"))
        {
            return Err(error(
                "check_executable",
                "Для этой проверки требуется разрешённая системная команда",
            ));
        }
        let mut sandbox = p.sandbox.clone();
        sandbox.codex_transport = false;
        sandbox.kimi_transport = false;
        sandbox.writable = false;
        Ok(super::admission::AdmittedAttempt {
            spec: SpawnSpec {
                executable: exe.into(),
                args: argv[1..].to_vec(),
                cwd: p.cwd.clone(),
                input: String::new(),
                timeout_ms,
                sandbox: Some(sandbox),
                full_containment: true,
                repository_locks: p.locks.clone(),
                broker_socket: None,
                tool_baseline: Some(tree.to_string()),
            },
        })
    }
}
