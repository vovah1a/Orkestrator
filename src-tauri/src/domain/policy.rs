use super::types::{AppError, Connection, ProjectPolicy};
use super::workflow::{Stage, StageKind};
use std::path::Path;

fn denied(list: &Option<Vec<String>>, value: &str) -> bool {
    list.as_ref()
        .is_some_and(|items| !items.iter().any(|item| item == value))
}

pub fn check_connection(
    p: &ProjectPolicy,
    stage: &Stage,
    c: &Connection,
    errors: &mut Vec<AppError>,
) {
    let field = format!("stages.{}.connections.{}", stage.id, c.id);
    for (code, forbidden) in [
        ("disabled", !c.enabled),
        (
            "allowedConnectionIds",
            denied(&p.allowed_connection_ids, &c.id),
        ),
        ("allowedModelIds", denied(&p.allowed_model_ids, &c.model_id)),
        ("allowedKinds", denied(&p.allowed_kinds, &c.kind)),
        ("network", !p.external_network && c.network != "offline"),
        ("command", !p.commands && c.command.is_some()),
    ] {
        if forbidden {
            errors.push(AppError::new(
                code,
                &field,
                "Профиль недоступен для этого проекта",
            ));
        }
    }
    if let StageKind::Model {
        required_capabilities,
        ..
    } = &stage.kind
    {
        for capability in required_capabilities {
            if !c.capabilities.contains(capability) {
                errors.push(AppError::new(
                    "capability",
                    &field,
                    "В профиле отсутствует требуемая возможность",
                ));
            }
        }
    }
}

pub fn check_access(p: &ProjectPolicy, s: &Stage, errors: &mut Vec<AppError>) {
    let field = format!("stages.{}.access", s.id);
    if s.access.command && !p.commands {
        errors.push(AppError::new("command", &field, "Команды запрещены"));
    }
    if s.access.external_network && !p.external_network {
        errors.push(AppError::new("network", &field, "Внешняя сеть запрещена"));
    }
    if let StageKind::Tool { tool } = &s.kind
        && (!p.tools || denied(&p.allowed_tools, tool))
    {
        errors.push(AppError::new("tool", &field, "Инструмент запрещён"));
    }
    for (paths, allowed) in [
        (&s.access.read_paths, p.read_files),
        (&s.access.write_paths, p.write_files),
    ] {
        for path in paths {
            let path = Path::new(path);
            if !allowed
                || !path.is_absolute()
                || path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
                || p.allowed_folders
                    .as_ref()
                    .is_some_and(|dirs| !dirs.iter().any(|dir| path.starts_with(dir)))
                || p.protected_folders
                    .iter()
                    .any(|dir| path.starts_with(dir) || Path::new(dir).starts_with(path))
            {
                errors.push(AppError::new("file", &field, "Запрошенный путь запрещён"));
            }
        }
    }
}
