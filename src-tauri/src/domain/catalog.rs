use super::{plan::applicable, types::*, workflow::StageKind};
use std::{
    collections::HashSet,
    path::{Component, Path},
};

fn invalid(field: &str) -> AppError {
    AppError::new("invalid", field, "Недопустимое значение")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && !matches!(
            id,
            "next" | "finish" | "stop" | "prototype" | "__proto__" | "constructor"
        )
}

fn valid_path(path: &str) -> bool {
    Path::new(path).is_absolute()
        && !Path::new(path)
            .components()
            .any(|c| c == Component::ParentDir)
        && !path.chars().any(|c| c.is_control() || c == '\\')
}

fn entities<'a>(
    items: impl Iterator<Item = (&'a String, &'a String)>,
    field: &str,
) -> Result<(), AppError> {
    let mut ids = HashSet::new();
    for (id, name) in items {
        if !valid_id(id) || !ids.insert(id) || name.trim().is_empty() {
            return Err(invalid(field));
        }
    }
    Ok(())
}

pub(super) fn validate_settings(
    c: &Catalog,
    settings: &Settings,
    kind: Option<&StageKind>,
) -> Result<(), AppError> {
    if let Some(kind) = kind {
        let fields = serde_json::to_value(settings).expect("serializable settings");
        for key in fields.as_object().unwrap().keys() {
            if !applicable(kind, key) {
                return Err(invalid(&format!("settings.{key}")));
            }
        }
    }
    let mut fallback = HashSet::new();
    if settings
        .fallback_connection_ids
        .iter()
        .flatten()
        .any(|id| !fallback.insert(id))
    {
        return Err(invalid("fallbackConnectionIds"));
    }
    for id in settings.connection_id.iter().chain(fallback.into_iter()) {
        if !c.connections.iter().any(|p| p.id == *id) {
            return Err(invalid("connectionId"));
        }
    }
    Ok(())
}

pub fn validate_catalog(c: &Catalog) -> Result<(), AppError> {
    entities(
        c.connections.iter().map(|p| (&p.id, &p.name)),
        "connections",
    )?;
    entities(c.projects.iter().map(|p| (&p.id, &p.name)), "projects")?;
    entities(c.modes.iter().map(|p| (&p.id, &p.name)), "modes")?;
    entities(c.workflows.iter().map(|p| (&p.id, &p.name)), "workflows")?;
    validate_settings(c, &c.global, None)?;
    let global = serde_json::to_value(&c.global).expect("serializable settings");
    for key in [
        "fallbackConnectionIds",
        "effort",
        "instructions",
        "contextTokens",
        "responseTokens",
        "timeoutMinutes",
        "maxAttempts",
        "maxCycles",
        "maxSubagents",
        "durationMinutes",
        "parallelism",
        "tokenBudget",
        "checks",
        "unknownUsage",
        "cache",
        "compressContext",
    ] {
        if global.get(key).is_none() {
            return Err(invalid(&format!("global.{key}")));
        }
    }
    for profile in &c.connections {
        super::profile::validate(profile)?;
        if profile.model_id.trim().is_empty()
            || !matches!(profile.network.as_str(), "offline" | "unknown" | "external")
        {
            return Err(invalid("connection.modelId/network"));
        }
        let cli = match (profile.kind.as_str(), profile.transport.as_deref()) {
            ("cli", None) | ("local", Some("cli")) => true,
            ("api", None) | ("local", Some("http")) => false,
            _ => return Err(invalid("connection.kind")),
        };
        if cli {
            if profile.command.as_ref().is_none_or(|s| s.trim().is_empty())
                || profile.endpoint.is_some()
                || profile.adapter.is_some()
            {
                return Err(invalid("connection.command"));
            }
        } else if profile
            .endpoint
            .as_ref()
            .is_none_or(|s| s.trim().is_empty())
            || profile.adapter.as_ref().is_none_or(|s| s.trim().is_empty())
            || profile.command.is_some()
            || !profile.args.is_empty()
            || !profile.env_refs.is_empty()
        {
            return Err(invalid("connection.endpoint"));
        }
    }
    for mode in &c.modes {
        if !matches!(
            mode.id.as_str(),
            "speed" | "quality" | "reliability" | "economy"
        ) {
            return Err(invalid("mode.id"));
        }
        validate_settings(c, &mode.defaults, None)?;
    }
    for p in &c.projects {
        validate_settings(c, &p.defaults, None)?;
        if p.folder
            .iter()
            .chain(&p.policy.protected_folders)
            .chain(p.policy.allowed_folders.iter().flatten())
            .any(|s| !valid_path(s))
        {
            return Err(invalid("project.folder"));
        }
        for id in p.policy.allowed_connection_ids.iter().flatten() {
            if !c.connections.iter().any(|c| c.id == *id) {
                return Err(invalid("policy.allowedConnectionIds"));
            }
        }
    }
    for w in &c.workflows {
        validate_settings(c, &w.defaults, None)?;
        w.validate_routes()
            .map_err(|e| AppError::new("route", "workflow.stages", &e))?;
        entities(w.stages.iter().map(|s| (&s.id, &s.name)), "workflow.stages")?;
        for s in &w.stages {
            if w.retired_stage_ids.contains(&s.id) {
                return Err(invalid("workflow.retiredStageIds"));
            }
            if matches!(&s.kind, StageKind::Tool { tool } if tool.trim().is_empty()) {
                return Err(invalid("stage.tool"));
            }
            if s.access
                .read_paths
                .iter()
                .chain(&s.access.write_paths)
                .any(|s| !valid_path(s))
            {
                return Err(invalid("stage.access"));
            }
            validate_settings(c, &s.settings, Some(&s.kind))?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum Entity {
    Project(Project),
    Workflow(super::workflow::Workflow),
    Connection(Connection),
    Mode(Mode),
    Global(Settings),
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Collection {
    Project,
    Workflow,
    Connection,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(
    tag = "action",
    content = "payload",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum CatalogEdit {
    Create(Entity),
    Update { id: String, entity: Entity },
    Delete { collection: Collection, id: String },
}

fn set<T>(
    items: &mut Vec<T>,
    id: fn(&T) -> &str,
    target: Option<&str>,
    draft: T,
) -> Result<(), AppError> {
    if let Some(target) = target {
        if target != id(&draft) {
            return Err(invalid("id"));
        }
        let item = items
            .iter_mut()
            .find(|item| id(item) == target)
            .ok_or_else(|| invalid("id"))?;
        *item = draft;
    } else {
        if items.iter().any(|item| id(item) == id(&draft)) {
            return Err(invalid("id"));
        }
        items.push(draft);
    }
    Ok(())
}

fn remove<T>(items: &mut Vec<T>, id: fn(&T) -> &str, target: &str) -> Result<(), AppError> {
    let position = items
        .iter()
        .position(|item| id(item) == target)
        .ok_or_else(|| invalid("id"))?;
    items.remove(position);
    Ok(())
}

pub fn save_entity(c: &Catalog, edit: CatalogEdit) -> Result<Catalog, AppError> {
    let mut next = c.clone();
    match edit {
        CatalogEdit::Delete { collection, id } => match collection {
            Collection::Connection => remove(&mut next.connections, |c| &c.id, &id)?,
            Collection::Workflow => remove(&mut next.workflows, |w| &w.id, &id)?,
            Collection::Project => remove(&mut next.projects, |p| &p.id, &id)?,
        },
        edit => {
            let (id, draft) = match edit {
                CatalogEdit::Update { id, entity } => (Some(id), entity),
                CatalogEdit::Create(entity) => (None, entity),
                CatalogEdit::Delete { .. } => unreachable!(),
            };
            let id = id.as_deref();
            match draft {
                Entity::Project(p) => set(&mut next.projects, |p| &p.id, id, p)?,
                Entity::Connection(c) => set(&mut next.connections, |c| &c.id, id, c)?,
                Entity::Mode(m) if id.is_some() => set(&mut next.modes, |m| &m.id, id, m)?,
                Entity::Global(g) if id == Some("global") => next.global = g,
                Entity::Workflow(mut w) => {
                    if let Some(old) = next.workflows.iter().find(|w| Some(w.id.as_str()) == id) {
                        let removed = old
                            .stages
                            .iter()
                            .filter(|s| !w.stages.iter().any(|n| n.id == s.id))
                            .map(|s| &s.id);
                        for retired in old.retired_stage_ids.iter().chain(removed) {
                            if !w.retired_stage_ids.contains(retired) {
                                w.retired_stage_ids.push(retired.clone())
                            }
                        }
                    }
                    set(&mut next.workflows, |w| &w.id, id, w)?;
                }
                _ => return Err(invalid("catalogEdit")),
            }
        }
    }
    validate_catalog(&next)?;
    Ok(next)
}
