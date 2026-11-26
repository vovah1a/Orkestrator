use super::{
    migrations::{database, sql},
    objects::ObjectStore,
};
use crate::domain::types::AppError;
use rusqlite::{Connection, OptionalExtension};
use std::{
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

fn fs_error(_: std::io::Error) -> AppError {
    AppError::new("storage_io", "workspace", "Каталог пространства недоступен")
}

pub(crate) fn private_dir(path: &Path) -> Result<(), AppError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(fs_error)?;
    let metadata = fs::symlink_metadata(path).map_err(fs_error)?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o200 == 0 {
        return Err(AppError::new(
            "read_only",
            "workspace",
            "Нужен доступный для записи каталог",
        ));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(path, Permissions::from_mode(0o700)).map_err(fs_error)?;
    }
    Ok(())
}

pub fn data_root() -> Result<PathBuf, AppError> {
    if let Some(path) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return Ok(path.join("orkestrator"));
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(".local/share/orkestrator"))
        .ok_or_else(|| AppError::new("data_home", "workspace", "Не задан домашний каталог"))
}

pub(super) struct Opened {
    pub generation: String,
    pub db: Connection,
    pub objects: ObjectStore,
    pub lock: File,
}

pub(crate) const CONTROL_SCHEMA: &[&str] = &[
    include_str!("../../migrations/002_control.sql"),
    include_str!("../../migrations/014_control_activation.sql"),
];
pub(crate) const WORKSPACE_SCHEMA: &[&str] = &[
    include_str!("../../migrations/001_workspace.sql"),
    include_str!("../../migrations/003_scheduler.sql"),
    include_str!("../../migrations/004_queue.sql"),
    include_str!("../../migrations/005_development.sql"),
    include_str!("../../migrations/006_stage_inputs.sql"),
    include_str!("../../migrations/007_schedule_limits.sql"),
    include_str!("../../migrations/008_budget.sql"),
    include_str!("../../migrations/009_admission_mount.sql"),
    include_str!("../../migrations/010_code_acceptance.sql"),
    include_str!("../../migrations/011_cli_usage.sql"),
    include_str!("../../migrations/012_fallback.sql"),
    include_str!("../../migrations/013_usage.sql"),
];

pub(super) fn open(root: &Path) -> Result<Opened, AppError> {
    private_dir(root)?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join("writer.lock"))
        .map_err(fs_error)?;
    lock.try_lock()
        .map_err(|_| AppError::new("busy", "workspace", "Хранилище уже открыто"))?;
    private_dir(&root.join("locks"))?;
    let mut control = database(&root.join("control.sqlite"), CONTROL_SCHEMA, true)?;
    let active: Option<String> = control
        .query_row(
            "SELECT generation FROM active_workspace WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    let create = active.is_none();
    let mut generation = match active {
        Some(id) => id,
        None => control
            .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))
            .map_err(sql)?,
    };
    if generation.len() != 32
        || !generation
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(AppError::new(
            "bad_generation",
            "workspace",
            "Некорректный идентификатор поколения",
        ));
    }
    let parent = root.join("workspaces");
    let pending: Option<String> = control
        .query_row(
            "SELECT previous FROM pending_activation WHERE singleton=1 AND current=?1",
            [&generation],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    if let Some(old) = pending.as_ref() {
        if old.len() != 32 || !old.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(AppError::new(
                "bad_generation",
                "workspace",
                "Повреждён указатель восстановления",
            ));
        }
        if verify_activation(&parent.join(&generation)).is_err() {
            verify_activation(&parent.join(old))?;
            let tx = control.transaction().map_err(sql)?;
            tx.execute(
                "UPDATE active_workspace SET generation=?1 WHERE singleton=1",
                [old],
            )
            .map_err(sql)?;
            tx.execute("DELETE FROM pending_activation", [])
                .map_err(sql)?;
            tx.commit().map_err(sql)?;
            generation = old.clone();
        }
    }
    let dir = parent.join(&generation);
    if create {
        private_dir(&parent)?;
        private_dir(&dir)?;
    }
    let mut db = database(&dir.join("workspace.sqlite"), WORKSPACE_SCHEMA, create)?;
    use rusqlite::functions::FunctionFlags;
    db.create_scalar_function(
        "unicode_lower",
        1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_DIRECTONLY,
        |ctx| Ok(ctx.get::<String>(0)?.to_lowercase()),
    )
    .map_err(sql)?;
    crate::application::recovery::recover_workspace(&mut db)?;
    super::catalog::ensure_modes(&mut db)?;
    let objects = ObjectStore::open(&dir.join("objects"))?;
    if create {
        for directory in [&dir, &parent, root] {
            File::open(directory)
                .and_then(|f| f.sync_all())
                .map_err(fs_error)?;
        }
        control
            .execute("INSERT INTO active_workspace VALUES (1,?1)", [&generation])
            .map_err(sql)?;
    }
    if pending.is_some() {
        control
            .execute("DELETE FROM pending_activation", [])
            .map_err(sql)?;
    }
    Ok(Opened {
        generation,
        db,
        objects,
        lock,
    })
}

fn verify_activation(dir: &Path) -> Result<(), AppError> {
    let db = Connection::open_with_flags(
        dir.join("workspace.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(sql)?;
    if db
        .query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))
        .map_err(sql)?
        != "ok"
    {
        return Err(AppError::new(
            "corrupt",
            "workspace",
            "Повреждён снимок пространства",
        ));
    }
    let objects = ObjectStore::open(&dir.join("objects"))?;
    let mut st = db
        .prepare("SELECT digest,size_bytes FROM objects")
        .map_err(sql)?;
    let mut rows = st.query([]).map_err(sql)?;
    while let Some(r) = rows.next().map_err(sql)? {
        objects.read(&crate::domain::types::ArtifactRef {
            digest: r.get(0).map_err(sql)?,
            size_bytes: r.get::<_, i64>(1).map_err(sql)? as u64,
        })?;
    }
    Ok(())
}
