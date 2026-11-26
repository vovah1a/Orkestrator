use super::migrations::sql;
use crate::domain::{
    catalog::{CatalogEdit, Collection, Entity, save_entity},
    plan::resolve_plan,
    types::*,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};

fn corrupt() -> AppError {
    AppError::new("corrupt", "catalog", "Повреждены настройки каталога")
}
fn decode<T: DeserializeOwned>(json: String) -> Result<T, AppError> {
    serde_json::from_str(&json).map_err(|_| corrupt())
}
fn entries<T: DeserializeOwned>(db: &Connection, query: &str) -> Result<Vec<T>, AppError> {
    let mut s = db.prepare(query).map_err(sql)?;
    let mut rows = s.query([]).map_err(sql)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().map_err(sql)? {
        out.push(decode(r.get(0).map_err(sql)?)?)
    }
    Ok(out)
}
pub(crate) fn read(db: &Connection) -> Result<Catalog, AppError> {
    let global: Option<String> = db
        .query_row(
            "SELECT value FROM workspace_settings WHERE key='global'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    Ok(Catalog{
        global:match global{Some(data)=>decode(data)?,None=>serde_json::from_value(serde_json::json!({
            "fallbackConnectionIds":[],"effort":"medium","instructions":"","contextTokens":8192,
            "responseTokens":2048,"timeoutMinutes":30,"maxAttempts":3,"maxCycles":3,"maxSubagents":0,
            "durationMinutes":120,"parallelism":1,"tokenBudget":null,"checks":"standard","unknownUsage":"continue","cache":false,"compressContext":false
        })).unwrap()},
        connections:entries(db,"SELECT config FROM connections ORDER BY rowid")?,
        modes:entries(db,"SELECT config FROM modes ORDER BY rowid")?,
        workflows:entries(db,"SELECT config FROM workflows ORDER BY rowid")?,
        projects:entries(db,"SELECT config FROM projects ORDER BY rowid")?,
    })
}

fn put<T: Serialize>(
    db: &Connection,
    table: &str,
    id: &str,
    rev: i64,
    value: &T,
) -> Result<(), AppError> {
    let statement = format!(
        "INSERT INTO {table}(id,revision,config) VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,config=excluded.config"
    );
    db.execute(
        &statement,
        params![id, rev, serde_json::to_string(value).unwrap()],
    )
    .map_err(sql)?;
    Ok(())
}

pub(super) fn save(
    db: &Connection,
    edit: CatalogEdit,
    expected: i64,
) -> Result<(String, i64), AppError> {
    let (table, id) = match &edit {
        CatalogEdit::Create(entity) | CatalogEdit::Update { entity, .. } => match entity {
            Entity::Project(v) => ("projects", v.id.clone()),
            Entity::Workflow(v) => ("workflows", v.id.clone()),
            Entity::Connection(v) => ("connections", v.id.clone()),
            Entity::Mode(v) => ("modes", v.id.clone()),
            Entity::Global(_) => ("workspace_settings", "global".into()),
        },
        CatalogEdit::Delete { collection, id } => (
            match collection {
                Collection::Project => "projects",
                Collection::Workflow => "workflows",
                Collection::Connection => "connections",
            },
            id.clone(),
        ),
    };
    let key = if table == "workspace_settings" {
        "key"
    } else {
        "id"
    };
    let rev: i64 = db
        .query_row(
            &format!("SELECT revision FROM {table} WHERE {key}=?1"),
            [&id],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .unwrap_or(0);
    if rev != expected {
        return Err(super::actions::revision_error(rev));
    }
    let next = save_entity(&read(db)?, edit.clone())?;
    let mut stmt = db
        .prepare("SELECT config FROM tasks WHERE config!='null'")
        .map_err(sql)?;
    let mut rows = stmt.query([]).map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        resolve_plan(&next, &decode(row.get(0).map_err(sql)?)?)?;
    }
    let revision = rev.checked_add(1).ok_or_else(corrupt)?;
    match edit {
        CatalogEdit::Delete { .. } => {
            if table == "workflows" {
                db.execute("DELETE FROM workflow_stages WHERE workflow_id=?1", [&id])
                    .map_err(sql)?;
            }
            db.execute(&format!("DELETE FROM {table} WHERE id=?1"), [&id])
                .map_err(sql)?;
        }
        CatalogEdit::Create(v) | CatalogEdit::Update { entity: v, .. } => match v {
            Entity::Connection(v) => put(db, table, &id, revision, &v)?,
            Entity::Project(v) => put(db, table, &id, revision, &v)?,
            Entity::Mode(v) => put(db, table, &id, revision, &v)?,
            Entity::Global(v) => {
                db.execute("INSERT INTO workspace_settings VALUES('global',?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value,revision=excluded.revision",params![revision,serde_json::to_string(&v).unwrap()]).map_err(sql)?;
            }
            Entity::Workflow(_) => {
                let w = next
                    .workflows
                    .iter()
                    .find(|w| w.id == id)
                    .ok_or_else(corrupt)?;
                put(db, table, &id, revision, w)?;
                db.execute("DELETE FROM workflow_stages WHERE workflow_id=?1", [&id])
                    .map_err(sql)?;
                for (n, s) in w.stages.iter().enumerate() {
                    db.execute(
                        "INSERT INTO workflow_stages VALUES(?1,?2,?3,?4)",
                        params![id, s.id, n as i64, serde_json::to_string(s).unwrap()],
                    )
                    .map_err(sql)?;
                }
            }
        },
    }
    Ok((id, revision))
}

pub(super) fn ensure_modes(db: &mut Connection) -> Result<(), AppError> {
    let tx = db.transaction().map_err(sql)?;
    let modes: Vec<Mode> =
        serde_json::from_str(include_str!("../domain/modes.json")).expect("bundled modes");
    for m in modes {
        tx.execute(
            "INSERT INTO modes(id,revision,config) VALUES(?1,1,?2) ON CONFLICT(id) DO NOTHING",
            params![m.id, serde_json::to_string(&m).unwrap()],
        )
        .map_err(sql)?;
    }
    tx.commit().map_err(sql)
}

pub(super) fn revisions(
    db: &Connection,
) -> Result<std::collections::BTreeMap<String, i64>, AppError> {
    let mut revisions = std::collections::BTreeMap::new();
    for (kind, table) in [
        ("project", "projects"),
        ("workflow", "workflows"),
        ("mode", "modes"),
        ("connection", "connections"),
        ("global", "workspace_settings"),
    ] {
        let key = if kind == "global" { "key" } else { "id" };
        let mut st = db
            .prepare(&format!("SELECT {key},revision FROM {table}"))
            .map_err(sql)?;
        let mut rows = st.query([]).map_err(sql)?;
        while let Some(r) = rows.next().map_err(sql)? {
            revisions.insert(
                format!("{kind}/{}", r.get::<_, String>(0).map_err(sql)?),
                r.get(1).map_err(sql)?,
            );
        }
    }
    Ok(revisions)
}
