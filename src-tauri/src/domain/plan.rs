use super::{policy, types::*, workflow::StageKind};
use serde_json::{Map, Value};

pub(crate) fn applicable(kind: &StageKind, key: &str) -> bool {
    match key {
        "timeoutMinutes" | "instructions" => true,
        "maxAttempts" => !matches!(kind, StageKind::Manual { .. }),
        "connectionId"
        | "fallbackConnectionIds"
        | "effort"
        | "cache"
        | "compressContext"
        | "contextTokens"
        | "responseTokens"
        | "maxSubagents" => matches!(kind, StageKind::Model { .. }),
        _ => false,
    }
}

#[derive(Default)]
struct Layer {
    values: Map<String, Value>,
    sources: Sources,
}
impl Layer {
    fn apply(&mut self, source: &str, values: &Settings, kind: Option<&StageKind>) {
        let Value::Object(fields) = serde_json::to_value(values).expect("serializable settings")
        else {
            unreachable!()
        };
        for (key, value) in fields {
            if kind.is_none_or(|k| applicable(k, &key)) {
                self.sources.insert(key.clone(), source.into());
                self.values.insert(key, value);
            }
        }
    }

    fn limit(
        &mut self,
        key: &str,
        ceiling: Option<u64>,
        source: &str,
        prefix: &str,
        clamps: &mut Vec<Clamp>,
    ) {
        let (Some(to), Some(from)) = (ceiling, self.values.get(key)) else {
            return;
        };
        if from.as_u64().is_some_and(|v| v <= to) {
            return;
        }
        clamps.push(Clamp {
            path: format!("{prefix}.{key}"),
            from: from.clone(),
            to,
            source: source.into(),
            previous_source: self.sources[key].clone(),
        });
        self.values.insert(key.into(), to.into());
        self.sources.insert(key.into(), source.into());
    }

    fn ceilings(&mut self, p: &ProjectPolicy, prefix: &str, clamps: &mut Vec<Clamp>) {
        for (key, cap) in [
            ("tokenBudget", p.token_budget),
            ("maxCycles", p.max_cycles),
            ("maxSubagents", p.max_subagents),
            ("timeoutMinutes", p.timeout_minutes.map(|v| v.get())),
            ("durationMinutes", p.duration_minutes.map(|v| v.get())),
            ("parallelism", p.parallelism.map(|v| v.get())),
            ("maxAttempts", p.max_attempts.map(|v| v.get())),
            ("contextTokens", p.context_tokens.map(|v| v.get())),
            ("responseTokens", p.response_tokens.map(|v| v.get())),
        ] {
            self.limit(key, cap, &format!("project.policy.{key}"), prefix, clamps);
        }
    }

    fn settings(self) -> (Settings, Sources) {
        (
            serde_json::from_value(Value::Object(self.values)).expect("valid resolved settings"),
            self.sources,
        )
    }
}

pub fn resolve_plan(c: &Catalog, t: &TaskConfig) -> Result<EffectivePlan, AppError> {
    super::catalog::validate_catalog(c)?;
    let missing = |field| AppError::new("reference", field, "Ссылка на отсутствующий объект");
    let p = c
        .projects
        .iter()
        .find(|p| p.id == t.project_id)
        .ok_or_else(|| missing("projectId"))?;
    let w = c
        .workflows
        .iter()
        .find(|w| w.id == t.workflow_id)
        .ok_or_else(|| missing("workflowId"))?;
    let m = c
        .modes
        .iter()
        .find(|m| m.id == t.mode_id)
        .ok_or_else(|| missing("modeId"))?;
    super::catalog::validate_settings(c, &t.overrides.settings, None)?;
    for (id, settings) in &t.overrides.stages {
        let stage = w
            .stages
            .iter()
            .find(|s| s.id == *id)
            .ok_or_else(|| missing("overrides.stages"))?;
        super::catalog::validate_settings(c, settings, Some(&stage.kind))?;
    }

    let layers = |stage: Option<&super::workflow::Stage>| {
        let mut fields = Layer::default();
        let kind = stage.map(|s| &s.kind);
        for (source, values) in [
            ("global", &c.global),
            ("project", &p.defaults),
            ("workflow", &w.defaults),
        ] {
            fields.apply(source, values, kind);
        }
        if let Some(s) = stage {
            fields.apply("workflow.stage", &s.settings, kind);
        }
        fields.apply("mode", &m.defaults, kind);
        fields.apply("task", &t.overrides.settings, kind);
        if let Some(layer) = stage.and_then(|s| t.overrides.stages.get(&s.id)) {
            fields.apply("task.stage", layer, kind);
        }
        fields
    };
    let mut clamps = Vec::new();
    let mut common = layers(None);
    if !common.values.contains_key("budgetControl") {
        common
            .values
            .insert("budgetControl".into(), "normal".into());
        common
            .sources
            .insert("budgetControl".into(), "global".into());
    }
    common.ceilings(&p.policy, "settings", &mut clamps);
    for (key, ceiling) in [
        ("responseTokens", "contextTokens"),
        ("timeoutMinutes", "durationMinutes"),
    ] {
        common.limit(
            key,
            common.values.get(ceiling).and_then(Value::as_u64),
            &format!("settings.{ceiling}"),
            "settings",
            &mut clamps,
        );
    }
    let budget = common.values.get("tokenBudget").and_then(Value::as_u64);
    if matches!(p.policy.unknown_usage, UnknownUsage::Stop)
        || (budget.is_some()
            && common
                .sources
                .get("unknownUsage")
                .is_none_or(|s| s == "global"))
    {
        let source = if matches!(p.policy.unknown_usage, UnknownUsage::Stop) {
            "project.policy.unknownUsage"
        } else {
            "budget.default"
        };
        common.sources.insert("unknownUsage".into(), source.into());
        common.values.insert("unknownUsage".into(), "stop".into());
    }
    let (settings, sources) = common.settings();
    let mut errors = Vec::new();
    let mut stages = Vec::new();
    for stage in &w.stages {
        let path = format!("stages.{}", stage.id);
        let mut fields = layers(Some(stage));
        fields.ceilings(&p.policy, &path, &mut clamps);
        fields.limit(
            "timeoutMinutes",
            settings.duration_minutes.map(|v| v.get()),
            "settings.durationMinutes",
            &path,
            &mut clamps,
        );
        policy::check_access(&p.policy, stage, &mut errors);
        let mut connections = Vec::new();
        if matches!(stage.kind, StageKind::Model { .. }) {
            if budget == Some(0) {
                errors.push(AppError::new(
                    "tokenBudget",
                    &path,
                    "Нулевой бюджет блокирует модельный этап",
                ));
            }
            let primary = fields.values.get("connectionId").and_then(Value::as_str);
            if primary.is_none() {
                errors.push(AppError::new(
                    "connection_required",
                    &format!("{path}.connectionId"),
                    "Назначьте основное подключение",
                ));
            }
            let mut ids: Vec<String> = primary.into_iter().map(str::to_owned).collect();
            if let Some(list) = fields
                .values
                .get("fallbackConnectionIds")
                .and_then(Value::as_array)
            {
                ids.extend(list.iter().filter_map(Value::as_str).map(str::to_owned));
            }
            for id in ids {
                if connections.iter().any(|c: &Connection| c.id == id) {
                    continue;
                }
                let profile = c
                    .connections
                    .iter()
                    .find(|c| c.id == id)
                    .ok_or_else(|| missing("connectionId"))?;
                policy::check_connection(&p.policy, stage, profile, &mut errors);
                fields.limit(
                    "contextTokens",
                    profile.context_limit.map(|v| v.get()),
                    &format!("connections.{id}.contextLimit"),
                    &path,
                    &mut clamps,
                );
                connections.push(profile.clone());
            }
            fields.limit(
                "responseTokens",
                fields.values.get("contextTokens").and_then(Value::as_u64),
                &format!("{path}.contextTokens"),
                &path,
                &mut clamps,
            );
        }
        let (settings, sources) = fields.settings();
        stages.push(EffectiveStage {
            stage: stage.clone(),
            settings,
            sources,
            connections,
        });
    }
    if p.policy.require_approval
        && let Some(id) = w
            .unapproved_finish()
            .map_err(|e| AppError::new("route", "workflow", &e))?
    {
        errors.push(AppError::new(
            "approval",
            &format!("stages.{id}"),
            "Возможен обход утверждения",
        ));
    }
    Ok(EffectivePlan {
        runnable: errors.is_empty(),
        settings,
        sources,
        policy: p.policy.clone(),
        stages,
        clamps,
        errors,
    })
}
