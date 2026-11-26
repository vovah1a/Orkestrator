use super::{check, invalid, manifest::Manifest};
use crate::{
    domain::{
        catalog::validate_catalog,
        plan::resolve_plan,
        types::{AppError, TaskConfig},
    },
    storage::{
        catalog,
        generations::WORKSPACE_SCHEMA,
        migrations::{database, sql},
    },
};
use rusqlite::{
    Connection, OpenFlags, config::DbConfig, limits::Limit, params_from_iter, types::Value,
};
use std::{collections::BTreeSet, path::Path, sync::atomic::AtomicBool};
type SchemaEntry = (String, String, String, Option<String>);
fn schema(db: &Connection) -> Result<Vec<SchemaEntry>, AppError> {
    db.prepare("SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name LIMIT 257")
        .map_err(sql)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)
}
fn no_rows(db: &Connection, query: &str) -> Result<(), AppError> {
    if db.prepare(query).map_err(sql)?.exists([]).map_err(sql)? {
        Err(invalid())
    } else {
        Ok(())
    }
}
fn domain(db: &Connection, m: &Manifest) -> Result<(), AppError> {
    for table in ["projects", "workflows", "connections", "modes"] {
        let huge: bool = db
            .query_row(
                &format!(
                    "SELECT count(*)>8192 OR coalesce(sum(length(config)),0)>33554432 FROM {table}"
                ),
                [],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if huge {
            return Err(invalid());
        }
    }
    histories(db)?;
    let c = catalog::read(db)?;
    validate_catalog(&c)?;
    for table in ["projects", "modes", "connections", "workflows"] {
        no_rows(
            db,
            &format!(
                "SELECT 1 FROM {table} WHERE json_extract(config,'$.id') IS NOT id OR revision<1 LIMIT 1"
            ),
        )?;
    }
    no_rows(
        db,
        "SELECT 1 FROM tasks WHERE length(id)=0 OR length(id)>128 OR id GLOB '*[^A-Za-z0-9_-]*' OR revision<1 OR status NOT IN ('draft','queued','running','awaiting_decision','blocked','stopped','completed','interrupted') LIMIT 1",
    )?;
    no_rows(
        db,
        "SELECT 1 FROM attempts a JOIN runs r ON a.run_id=r.id JOIN stage_instances s ON a.instance_id=s.id WHERE s.task_id<>r.task_id OR a.status NOT IN ('prepared','running','completed','succeeded','failed','interrupted','cancelled') LIMIT 1",
    )?;
    no_rows(
        db,
        "SELECT 1 FROM schedule s JOIN work_items w ON w.id=s.work_item_id WHERE s.task_id<>w.task_id LIMIT 1",
    )?;
    no_rows(
        db,
        "SELECT 1 FROM workspace_settings WHERE key='theme' AND json_extract(value,'$') NOT IN ('light','dark','system') LIMIT 1",
    )?;
    let mut st = db
        .prepare("SELECT id,config,project_id,workflow_id,mode_id FROM tasks WHERE config<>'null'")
        .map_err(sql)?;
    let mut rows = st.query([]).map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        let raw: String = row.get(1).map_err(sql)?;
        let cfg: TaskConfig = serde_json::from_str(&raw).map_err(|_| invalid())?;
        if [
            cfg.project_id.as_str(),
            cfg.workflow_id.as_str(),
            cfg.mode_id.as_str(),
        ] != [
            row.get_ref(2)
                .map_err(sql)?
                .as_str()
                .map_err(|_| invalid())?,
            row.get_ref(3)
                .map_err(sql)?
                .as_str()
                .map_err(|_| invalid())?,
            row.get_ref(4)
                .map_err(sql)?
                .as_str()
                .map_err(|_| invalid())?,
        ] {
            return Err(invalid());
        }
        resolve_plan(&c, &cfg)?;
    }
    let mut objects: BTreeSet<&str> = m
        .files
        .iter()
        .filter_map(|f| f.path.strip_prefix("objects/"))
        .collect();
    let mut stmt = db
        .prepare("SELECT digest,size_bytes FROM objects")
        .map_err(sql)?;
    let mut rows = stmt.query([]).map_err(sql)?;
    let sizes: std::collections::BTreeMap<_, _> =
        m.files.iter().map(|f| (f.path.as_str(), f.size)).collect();
    while let Some(r) = rows.next().map_err(sql)? {
        let id: String = r.get(0).map_err(sql)?;
        let size: i64 = r.get(1).map_err(sql)?;
        if !objects.remove(id.as_str())
            || sizes.get(format!("objects/{id}").as_str()).copied() != u64::try_from(size).ok()
        {
            return Err(invalid());
        }
    }
    if !objects.is_empty() {
        return Err(invalid());
    }
    for t in [
        "projects",
        "tasks",
        "messages",
        "attempts",
        "objects",
        "usage_records",
        "artifact_versions",
        "decisions",
    ] {
        let count: i64 = db
            .query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0))
            .map_err(sql)?;
        if m.counts.get(t) != Some(&count) {
            return Err(invalid());
        }
    }
    Ok(())
}
pub(super) fn rebuild(dir: &Path, m: &Manifest, cancel: &AtomicBool) -> Result<(), AppError> {
    let src = Connection::open_with_flags(
        dir.join("source.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(sql)?;
    src.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)
        .map_err(sql)?;
    src.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .map_err(sql)?;
    src.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)
        .map_err(sql)?;
    src.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)
        .map_err(sql)?;
    src.set_limit(Limit::SQLITE_LIMIT_LENGTH, 16 << 20)
        .map_err(sql)?;
    src.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)
        .map_err(sql)?;
    let version: u32 = src
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(sql)?;
    if version != m.schema {
        return Err(invalid());
    }
    let mut db = database(&dir.join("workspace.sqlite"), WORKSPACE_SCHEMA, true)?;
    let trusted = schema(&db)?;
    if trusted != schema(&src)? {
        return Err(invalid());
    }
    if src
        .query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0))
        .map_err(sql)?
        != "ok"
    {
        return Err(invalid());
    }
    let tx = db.transaction().map_err(sql)?;
    tx.pragma_update(None, "defer_foreign_keys", true)
        .map_err(sql)?;
    for (_, name, _, _) in trusted.iter().filter(|(kind, _, _, _)| kind == "table") {
        if name == "schema_migrations" {
            let versions = |conn: &Connection| {
                conn.prepare("SELECT version FROM schema_migrations ORDER BY version")?
                    .query_map([], |r| r.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            };
            if versions(&src).map_err(sql)? != versions(&tx).map_err(sql)? {
                return Err(invalid());
            }
            continue;
        }
        if matches!(
            name.as_str(),
            "snapshot_pins" | "pinned_objects" | "sqlite_sequence"
        ) {
            continue;
        }
        // All SQL identifiers originate from our freshly migrated database.
        let mut stmt = src
            .prepare(&format!("SELECT rowid,* FROM \"{name}\" ORDER BY rowid"))
            .map_err(sql)?;
        let cols: Vec<_> = stmt
            .column_names()
            .skip(1)
            .map(|c| format!("\"{c}\""))
            .collect();
        let parameters = vec!["?"; cols.len() + 1].join(",");
        let mut write = tx
            .prepare(&format!(
                "INSERT INTO \"{name}\"(rowid,{}) VALUES({parameters})",
                cols.join(",")
            ))
            .map_err(sql)?;
        let mut rows = stmt.query([]).map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            check(cancel)?;
            let values = (0..=cols.len())
                .map(|i| row.get::<_, Value>(i))
                .collect::<Result<Vec<Value>, _>>()
                .map_err(sql)?;
            write.execute(params_from_iter(values)).map_err(sql)?;
        }
    }
    no_rows(&tx, "PRAGMA foreign_key_check")?;
    let high: Option<i64> = src
        .query_row(
            "SELECT max(seq) FROM sqlite_sequence WHERE name='execution_events'",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if let Some(high) = high {
        let max: i64 = tx
            .query_row(
                "SELECT coalesce(max(sequence),0) FROM execution_events",
                [],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if high < max {
            return Err(invalid());
        }
        tx.execute(
            "DELETE FROM sqlite_sequence WHERE name='execution_events'",
            [],
        )
        .map_err(sql)?;
        tx.execute(
            "INSERT INTO sqlite_sequence(name,seq) VALUES('execution_events',?1)",
            [high],
        )
        .map_err(sql)?;
    }
    domain(&tx, m)?;
    tx.commit().map_err(sql)?;
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")
        .map_err(sql)?;
    Ok(())
}

fn json_rows<T: serde::de::DeserializeOwned>(
    db: &Connection,
    query: &str,
    mut validate: impl FnMut(T) -> Result<(), AppError>,
) -> Result<(), AppError> {
    let mut st = db.prepare(query).map_err(sql)?;
    let mut rows = st.query([]).map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        let raw: String = row.get(0).map_err(sql)?;
        validate(serde_json::from_str(&raw).map_err(|_| invalid())?)?;
    }
    Ok(())
}
fn histories(db: &Connection) -> Result<(), AppError> {
    use crate::domain::{
        budget::{BudgetLedger, UsageDelta},
        types::EffectivePlan,
        workflow::{PlannedItem, validate_decomposition},
    };
    json_rows(db, "SELECT plan FROM attempts", |p: EffectivePlan| {
        for stage in p.stages {
            for profile in stage.connections {
                crate::domain::profile::validate(&profile)?;
            }
        }
        Ok(())
    })?;
    json_rows(
        db,
        "SELECT findings FROM repository_findings",
        |h: crate::storage::HarnessFindings| h.validate(),
    )?;
    json_rows(
        db,
        "SELECT plan FROM decompositions",
        |items: Vec<PlannedItem>| validate_decomposition(&[], &items),
    )?;
    json_rows(db, "SELECT ledger FROM task_budgets", |_: BudgetLedger| {
        Ok(())
    })?;
    json_rows(
        db,
        "SELECT usage FROM attempt_reservations WHERE usage IS NOT NULL UNION ALL SELECT reported_usage FROM attempt_reservations WHERE reported_usage IS NOT NULL",
        |_: UsageDelta| Ok(()),
    )?;
    json_rows(
        db,
        "SELECT sandbox FROM attempt_reservations WHERE sandbox IS NOT NULL",
        |_: crate::execution::sandbox::SandboxSpec| Ok(()),
    )?;
    no_rows(
        db,
        "SELECT 1 FROM usage_records u JOIN attempts a ON a.id=u.attempt_id JOIN runs r ON r.id=a.run_id WHERE json_type(snapshot,'$.model') IS NOT 'text' OR json_extract(snapshot,'$.chat') IS NOT r.task_id OR json_type(snapshot,'$.stage') IS NOT 'text' OR json_type(snapshot,'$.workflow') IS NOT 'text' LIMIT 1",
    )?;
    no_rows(
        db,
        "SELECT 1 FROM attempts a JOIN attempts p ON p.id=a.parent_id WHERE a.id=p.id OR p.parent_id IS NOT NULL OR a.run_id<>p.run_id LIMIT 1",
    )?;
    no_rows(
        db,
        "SELECT 1 FROM attempt_reservations r JOIN attempts a ON a.id=r.attempt_id JOIN runs u ON u.id=a.run_id WHERE r.task_id<>u.task_id OR source NOT IN ('codex','kimi','fixture') LIMIT 1",
    )?;
    no_rows(
        db,
        "SELECT 1 FROM tasks WHERE config='null' AND (project_id IS NOT NULL OR workflow_id IS NOT NULL OR mode_id IS NOT NULL) LIMIT 1",
    )?;
    no_rows(
        db,
        "SELECT 1 FROM decisions WHERE decision NOT IN ('approved','returned') LIMIT 1",
    )?;
    Ok(())
}
