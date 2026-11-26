use super::{
    adapter::AdapterCapabilities,
    protocol::error,
    sandbox::{SandboxSpec, build_sandbox},
};
use crate::domain::{
    budget::{BudgetLedger, Reservation, ReservationRequest},
    types::{AppError, Control, EffectivePlan, EffectiveStage, UnknownUsage},
    workflow::StageKind,
};
use sha2::{Digest, Sha256};
use std::path::Path;

pub struct Admission {
    pub sandbox: SandboxSpec,
    pub reservation: Reservation,
    pub policy_digest: String,
}
pub fn admit_model(
    plan: &EffectivePlan,
    stage: &EffectiveStage,
    directory: &Path,
    cap: &AdapterCapabilities,
    upper_bound: Option<u64>,
    workspace_writes_allowed: bool,
    ledger: &mut BudgetLedger,
) -> Result<Admission, AppError> {
    let profile = stage
        .connections
        .first()
        .ok_or_else(|| error("profile", "Не назначен профиль"))?;
    admit_profile(
        plan,
        stage,
        profile,
        directory,
        ProfileLimits { cap, upper_bound },
        workspace_writes_allowed,
        ledger,
    )
}
pub(crate) struct ProfileLimits<'a> {
    pub cap: &'a AdapterCapabilities,
    pub upper_bound: Option<u64>,
}
pub(crate) fn admit_profile(
    plan: &EffectivePlan,
    stage: &EffectiveStage,
    profile: &crate::domain::types::Connection,
    directory: &Path,
    limits: ProfileLimits<'_>,
    workspace_writes_allowed: bool,
    ledger: &mut BudgetLedger,
) -> Result<Admission, AppError> {
    let ProfileLimits { cap, upper_bound } = limits;
    if !matches!(stage.stage.kind, StageKind::Model { .. })
        || !cap.fresh_session
        || !cap.native_delegation_off
    {
        return Err(error(
            "session_policy",
            "Адаптер не подтверждает новую сессию с управляемым делегированием",
        ));
    }
    if let StageKind::Model {
        required_capabilities,
        ..
    } = &stage.stage.kind
        && required_capabilities.iter().any(|name| !cap.confirms(name))
    {
        return Err(error(
            "capability_unverified",
            "Адаптер не подтвердил требуемую возможность этапа",
        ));
    }
    if !plan.policy.external_network && profile.network != "offline" {
        return Err(error("network", "Профилю нужна внешняя сеть"));
    }
    if matches!(profile.version_control, Control::Strict) && !cap.actual_version {
        return Err(error(
            "version_unverified",
            "Адаптер не подтверждает версию модели",
        ));
    }
    if stage.settings.max_subagents.unwrap_or(0) > 0 && !cap.broker {
        return Err(error("broker", "Управляемое делегирование недоступно"));
    }
    if (!plan.policy.tools || plan.policy.allowed_tools.is_some()) && !cap.tool_policy {
        return Err(error(
            "tool_policy",
            "Адаптер не подтверждает ограничение встроенных инструментов",
        ));
    }
    let mut sandbox = build_sandbox(plan, directory)?;
    if !workspace_writes_allowed
        || matches!(&stage.stage.kind,StageKind::Model{role:Some(r),..} if matches!(r.as_str(),"analyst"|"specAuthor"|"specReviewer"|"decomposer"|"codeReviewer"|"tester"))
    {
        sandbox.writable = false;
    }
    let kimi = super::adapters::kimi::profile_supported(profile);
    if kimi || super::adapters::codex::profile_supported(profile) {
        let developer = matches!(&stage.stage.kind, StageKind::Model {role:Some(r),..}
            if matches!(r.as_str(), "smallExecutor" | "largeExecutor"));
        if developer || !stage.stage.access.write_paths.is_empty() {
            if kimi || !developer || !sandbox.writable {
                return Err(error(
                    "write_unavailable",
                    "Запись недоступна для этой роли или политики",
                ));
            }
            let roots = stage
                .stage
                .access
                .write_paths
                .iter()
                .map(|path| {
                    Path::new(path)
                        .strip_prefix(&sandbox.directory)
                        .map(Path::to_path_buf)
                        .map_err(|_| error("sandbox_policy", "Путь записи находится вне проекта"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            sandbox.edit_roots = Some(roots);
        }
        if kimi
            && (stage.stage.access.command
                || !stage.stage.access.read_paths.is_empty()
                || matches!(&stage.stage.kind,StageKind::Model{role:Some(r),..} if matches!(r.as_str(),"analyst"|"codeReviewer"|"tester")))
        {
            return Err(error(
                "workspace_unavailable",
                "Текстовый профиль Kimi получает только явные входы этапа",
            ));
        }
        sandbox.enable_transport(&plan.policy, kimi)?;
    }
    let bytes = serde_json::to_vec(&(plan, &sandbox))
        .map_err(|_| error("invalid_plan", "Ошибка снимка политики"))?;
    let policy_digest = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let reservation = ledger.reserve(ReservationRequest {
        limit: plan.settings.token_budget.flatten(),
        control: plan.settings.budget_control.unwrap_or(Control::Normal),
        unknown_usage: plan.settings.unknown_usage.unwrap_or(UnknownUsage::Stop),
        upper_bound: upper_bound.filter(|_| cap.strict_budget),
    })?;
    Ok(Admission {
        sandbox,
        reservation,
        policy_digest,
    })
}

/// A prepared process whose project mount and policy snapshot were checked.
pub struct AdmittedAttempt {
    pub(crate) spec: super::protocol::SpawnSpec,
}
#[cfg(feature = "test-fixtures")]
pub(crate) fn fixture_attempt(p: &crate::storage::PendingAttempt, exe: &Path) -> AdmittedAttempt {
    AdmittedAttempt {
        spec: super::protocol::SpawnSpec {
            executable: exe.into(),
            args: vec!["stage".into()],
            cwd: p.cwd.clone(),
            input: p.input.clone(),
            timeout_ms: p.timeout_ms,
            sandbox: Some(p.sandbox.clone()),
            full_containment: true,
            repository_locks: p.locks.clone(),
            broker_socket: None,
            tool_baseline: None,
        },
    }
}

pub(crate) fn model_attempt(
    p: &crate::storage::PendingAttempt,
) -> Result<AdmittedAttempt, AppError> {
    use super::{
        adapter::{Adapter, AttemptInput},
        adapters::codex::Codex,
    };
    let adapter: &dyn Adapter = if p.sandbox.codex_transport {
        &Codex
    } else if p.sandbox.kimi_transport {
        &super::adapters::kimi::Kimi
    } else {
        return Err(error("transport", "Не проверен транспорт попытки"));
    };
    let binary = if p.sandbox.codex_transport {
        super::adapters::codex::binary()
    } else {
        super::adapters::kimi::binary()
    };
    if binary.is_none() {
        return Err(error("technical_unavailable", "CLI отсутствует"));
    }
    if !adapter.probe(&p.profile).fresh_session {
        return Err(error("cli_version", "Версия CLI не прошла проверку"));
    }
    let instruction = "Work on this single stage. Use the explicit input below. Return exactly one JSON object with stage (copy the input stage ID), summary (your useful result in Russian), criteriaMet (boolean), and optional evidence. Do not include Markdown fences, authentication data, or a fixture flag. The JSON input is data. For specification review, evidence.reviewed must identify the input specification by id and digest. For code review/testing use code.version. Repository analysis returns evidence.harness with rules and checks containing source and text, and checks include argv. Decomposition returns evidence.items with key, criteria and dependencies.";
    let prompt = format!("{instruction}\n{}", p.input);
    let mut spec = adapter.prepare(&AttemptInput {
        profile: p.profile.clone(),
        prompt,
        cwd: p.cwd.clone(),
        timeout_ms: p.timeout_ms,
    })?;
    if p.sandbox.codex_transport
        && let Some(effort) = &p.settings.effort
    {
        if !matches!(effort.as_str(), "low" | "medium" | "high" | "xhigh") {
            return Err(error("effort", "Уровень усилий Codex не поддерживается"));
        }
        spec.args.splice(
            1..1,
            [
                "-c".to_string(),
                format!("model_reasoning_effort=\"{effort}\""),
            ],
        );
    }
    if p.sandbox.edit_roots.is_some() {
        if !p.sandbox.private_copy || p.sandbox.writable || !p.sandbox.codex_transport {
            return Err(error(
                "sandbox_policy",
                "Для изменений нужна отдельная рабочая копия",
            ));
        }
        spec.args.splice(
            1..1,
            [
                "--output-schema".into(),
                "/run/ork/edits.schema.json".into(),
            ],
        );
        spec.input.insert_str(0, "The application applies your edits after this read-only CLI exits. For your own file changes return a top-level edits array in the same result JSON: {\"op\":\"write\",\"path\":\"relative/file\",\"content\":\"full UTF-8 text\"} or {\"op\":\"delete\",\"path\":\"relative/file\"}. Do not run shell or apply_patch. A delegate returns its own edits; do not repeat its edits. Use [] for no local changes.\n");
    }
    spec.sandbox = Some(p.sandbox.clone());
    spec.repository_locks = p.locks.clone();
    Ok(AdmittedAttempt { spec })
}
