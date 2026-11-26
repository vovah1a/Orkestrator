use crate::domain::types::AppError;
use rusqlite::Connection;
use std::{path::Path, time::Duration};

pub(crate) fn sql(error: rusqlite::Error) -> AppError {
    use rusqlite::ErrorCode::*;
    let code = match error.sqlite_error_code() {
        Some(DatabaseBusy | DatabaseLocked) => "busy",
        Some(DiskFull) => "disk_full",
        Some(ReadOnly) => "read_only",
        Some(ConstraintViolation) => "constraint",
        _ => "storage",
    };
    AppError::new(code, "storage", "Не удалось выполнить операцию SQLite")
}

pub(crate) fn database(
    path: &Path,
    migrations: &[&str],
    create: bool,
) -> Result<Connection, AppError> {
    use rusqlite::OpenFlags;
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let mut db = Connection::open_with_flags(path, flags).map_err(sql)?;
    db.busy_timeout(Duration::from_millis(500)).map_err(sql)?;
    db.pragma_update(None, "foreign_keys", true).map_err(sql)?;
    let version: u32 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(sql)?;
    if version as usize > migrations.len() || (version == 0 && !create) {
        return Err(AppError::new(
            "schema_version",
            "storage",
            "Неподдерживаемая версия схемы",
        ));
    }
    let mode: String = db
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
        .map_err(sql)?;
    if mode != "wal" {
        return Err(AppError::new(
            "wal_required",
            "storage",
            "SQLite WAL недоступен",
        ));
    }
    db.pragma_update(None, "synchronous", "FULL").map_err(sql)?;
    if (version as usize) < migrations.len() {
        let tx = db.transaction().map_err(sql)?;
        for migration in &migrations[version as usize..] {
            tx.execute_batch(migration).map_err(sql)?;
        }
        tx.pragma_update(None, "user_version", migrations.len() as i64)
            .map_err(sql)?;
        tx.commit().map_err(sql)?;
    }
    Ok(db)
}
