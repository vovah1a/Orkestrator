//! Extract only manifest-listed regular files into a fresh private directory.
use super::{
    archive, check, error, invalid, io,
    manifest::{Manifest, Member},
    stream, validation,
};
use crate::{domain::types::AppError, storage::Store};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Seek,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use zip::unstable::read::ZipIterable;
pub struct ImportLimits {
    pub max_files: usize,
    pub max_bytes: u64,
    pub max_entry: u64,
    pub max_manifest: u64,
}
impl Default for ImportLimits {
    fn default() -> Self {
        Self {
            max_files: 100_002,
            max_bytes: 16 << 30,
            max_entry: 4 << 30,
            max_manifest: 24 << 20,
        }
    }
}
pub struct ImportPreview {
    pub(super) staging: tempfile::TempDir,
    pub(super) source: PathBuf,
    pub(super) generation: String,
    pub(super) digest: String,
    manifest: Manifest,
}
impl ImportPreview {
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub fn digest(&self) -> &str {
        &self.digest
    }
}
pub(super) fn open_file(path: &Path) -> Result<File, AppError> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(io)?;
    if !f.metadata().map_err(io)?.is_file() {
        return Err(invalid());
    }
    Ok(f)
}
fn hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn prepare_import(
    store: &Store,
    path: &Path,
    limits: &ImportLimits,
    cancel: &AtomicBool,
) -> Result<ImportPreview, AppError> {
    let mut file = open_file(path)?;
    let compressed = file.metadata().map_err(io)?.len();
    if compressed > limits.max_bytes {
        return Err(invalid());
    }
    let (_, digest) = stream(
        &mut file,
        &mut std::io::sink(),
        limits.max_bytes,
        cancel,
        |_| {},
    )?;
    file.rewind().map_err(io)?;
    let staging = tempfile::Builder::new()
        .prefix("import-")
        .tempdir_in(store.root().join("workspaces"))
        .map_err(io)?;
    fs::create_dir(staging.path().join("objects")).map_err(io)?;
    use std::os::fd::AsRawFd;
    let body = File::open(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(io)?;
    let mut zip = ZipIterable::try_new(file, Default::default())
        .map_err(archive)?
        .enforce_header_consistency(true);
    if zip.len() > limits.max_files || zip.len() < 2 {
        return Err(invalid());
    }
    let mut entries = zip
        .files_with_reader(body, Default::default())
        .map_err(archive)?;
    let mut seen = BTreeMap::new();
    let mut manifest = None;
    let mut total = 0u64;
    while let Some(member) = entries.next() {
        check(cancel)?;
        let mut member = member.map_err(archive)?;
        let name = std::str::from_utf8(member.name_raw())
            .map_err(|_| invalid())?
            .to_string();
        let size = member.size();
        if !member.is_file()
            || member.encrypted()
            || member
                .unix_mode()
                .is_some_and(|m| !matches!(m & 0o170000, 0 | 0o100000))
            || size > limits.max_entry
            || size > member.compressed_size().saturating_mul(4096).max(1 << 20)
            || seen.contains_key(&name)
        {
            return Err(invalid());
        }
        total = total
            .checked_add(size)
            .filter(|n| *n <= limits.max_bytes)
            .ok_or_else(invalid)?;
        if name == "manifest.json" {
            if manifest.is_some() || size > limits.max_manifest {
                return Err(invalid());
            }
            let mut data = Vec::new();
            let (read, _) = stream(&mut member, &mut data, size, cancel, |_| {})?;
            if read != size {
                return Err(invalid());
            }
            let m: Manifest = serde_json::from_slice(&data).map_err(|_| invalid())?;
            manifest = Some(m);
            continue;
        }
        let dst = if name == "workspace.sqlite" {
            staging.path().join("source.sqlite")
        } else if let Some(hash) = name.strip_prefix("objects/").filter(|s| hex(s)) {
            staging.path().join("objects").join(hash)
        } else {
            return Err(invalid());
        };
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dst)
            .map_err(io)?;
        let (actual, sha256) = stream(&mut member, &mut out, size, cancel, |_| {})?;
        if size != actual || name.strip_prefix("objects/").is_some_and(|v| v != sha256) {
            return Err(invalid());
        }
        out.sync_all().map_err(io)?;
        seen.insert(
            name.clone(),
            Member {
                path: name,
                size,
                sha256,
            },
        );
    }
    let m = manifest.ok_or_else(invalid)?;
    if m.format != 1 || m.schema as usize != crate::storage::generations::WORKSPACE_SCHEMA.len() {
        return Err(error(
            "archive_version",
            "Версия архива или схемы не поддерживается",
        ));
    }
    if m.files.len() != seen.len() || !seen.contains_key("workspace.sqlite") {
        return Err(invalid());
    }
    for member in &m.files {
        if seen.remove(&member.path).as_ref() != Some(member) {
            return Err(invalid());
        }
    }
    validation::rebuild(staging.path(), &m, cancel)?;
    fs::remove_file(staging.path().join("source.sqlite")).map_err(io)?;
    Ok(ImportPreview {
        staging,
        source: path.to_owned(),
        generation: store.generation().into(),
        digest,
        manifest: m,
    })
}

pub struct ConfirmedReplacement(String);
impl ConfirmedReplacement {
    pub fn confirm(digest: &str, accepted: bool) -> Result<Self, AppError> {
        if !accepted || !hex(digest) {
            return Err(error("confirmation", "Подтвердите замену пространства"));
        }
        Ok(Self(digest.to_string()))
    }
}
#[derive(serde::Serialize)]
pub struct ImportReport {
    pub generation: String,
    pub backup: PathBuf,
}
pub type PathMapping = BTreeMap<String, PathBuf>;
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fault {
    StageSync,
    AfterSync,
    BeforeBackup,
    AfterBackup,
    AfterRename,
    BeforePointer,
}

#[cfg(test)]
fn inject(fault: Option<Fault>, at: Fault) -> Result<(), AppError> {
    if fault == Some(at) {
        Err(io(std::io::Error::from_raw_os_error(libc::ENOSPC)))
    } else {
        Ok(())
    }
}
pub(crate) struct Activation {
    #[cfg(test)]
    fault: Option<Fault>,
    stage: tempfile::TempDir,
    base: String,
    cursor: i64,
}

fn map_projects(db: &mut rusqlite::Connection, mapping: &PathMapping) -> Result<(), AppError> {
    use crate::storage::{catalog, migrations::sql};
    let tx = db.transaction().map_err(sql)?;
    let mut cat = catalog::read(&tx)?;
    if mapping.keys().any(|id| {
        !cat.projects
            .iter()
            .any(|p| &p.id == id && p.folder.is_some())
    }) {
        return Err(invalid());
    }
    for project in &mut cat.projects {
        if let Some(new) = mapping.get(&project.id) {
            let old = PathBuf::from(project.folder.as_ref().ok_or_else(invalid)?);
            let new = new.canonicalize().map_err(io)?;
            if !new.is_dir() || new.parent().is_none() {
                return Err(invalid());
            }
            for path in project
                .policy
                .allowed_folders
                .iter_mut()
                .flatten()
                .chain(&mut project.policy.protected_folders)
            {
                if let Ok(rel) = Path::new(path).strip_prefix(&old) {
                    *path = new.join(rel).to_str().ok_or_else(invalid)?.into();
                }
            }
            project.folder = Some(new.to_str().ok_or_else(invalid)?.into());
            if project
                .policy
                .protected_folders
                .iter()
                .any(|p| new.starts_with(p))
                || project
                    .policy
                    .allowed_folders
                    .as_ref()
                    .is_some_and(|paths| !paths.iter().any(|p| new.starts_with(p)))
            {
                return Err(error("path_policy", "Папка недоступна по политике проекта"));
            }
            tx.execute(
                "UPDATE projects SET config=?2,revision=revision+1 WHERE id=?1",
                rusqlite::params![
                    project.id,
                    serde_json::to_string(project).map_err(|_| invalid())?
                ],
            )
            .map_err(sql)?;
        }
    }
    crate::domain::catalog::validate_catalog(&cat)?;
    // Runtime machine identities and locks cannot be transferred to a second host.
    tx.execute("DELETE FROM repository_reservations", [])
        .map_err(sql)?;
    tx.execute("DELETE FROM workspace_identities", [])
        .map_err(sql)?;
    tx.execute("INSERT OR REPLACE INTO workspace_settings(key,revision,value) SELECT 'unverified/'||id,1,'true' FROM connections",[]).map_err(sql)?;
    tx.commit().map_err(sql)
}
pub fn apply_import(
    store: &Store,
    preview: ImportPreview,
    mapping: &PathMapping,
    confirmation: ConfirmedReplacement,
    cancel: &AtomicBool,
) -> Result<ImportReport, AppError> {
    replace(
        store,
        preview,
        mapping,
        confirmation,
        cancel,
        #[cfg(test)]
        None,
    )
}
fn replace(
    store: &Store,
    preview: ImportPreview,
    mapping: &PathMapping,
    confirmation: ConfirmedReplacement,
    cancel: &AtomicBool,
    #[cfg(test)] fault: Option<Fault>,
) -> Result<ImportReport, AppError> {
    use crate::storage::{generations, migrations::sql};
    if preview.generation != store.generation() || preview.digest != confirmation.0 {
        return Err(error("stale_preview", "Предпросмотр устарел"));
    }
    let mut source = open_file(&preview.source)?;
    let (_, digest) = stream(
        &mut source,
        &mut std::io::sink(),
        ImportLimits::default().max_bytes,
        cancel,
        |_| {},
    )?;
    if digest != preview.digest {
        return Err(error(
            "archive_changed",
            "После предпросмотра архив изменился",
        ));
    }
    let mut staged =
        rusqlite::Connection::open(preview.staging.path().join("workspace.sqlite")).map_err(sql)?;
    staged
        .pragma_update(None, "foreign_keys", true)
        .map_err(sql)?;
    map_projects(&mut staged, mapping)?;
    crate::application::recovery::recover_workspace(&mut staged)?;
    drop(staged);
    for path in [
        preview.staging.path().join("workspace.sqlite"),
        preview.staging.path().join("objects"),
        preview.staging.path().into(),
    ] {
        #[cfg(test)]
        inject(fault, Fault::StageSync)?;
        File::open(path).and_then(|f| f.sync_all()).map_err(io)?;
    }
    #[cfg(test)]
    inject(fault, Fault::AfterSync)?;
    if let crate::application::queries::QueryResult::ActiveTasks(ids) =
        store.query_application(crate::application::queries::Query::ActiveTasks)?
        && !ids.is_empty()
    {
        return Err(error(
            "active_tasks",
            "Для замены остановите активные задачи",
        ));
    }
    let backups = store.root().join("backups");
    generations::private_dir(&backups)?;
    let backup = backups.join(format!(
        "{}-{}.zip",
        store.generation(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| invalid())?
            .as_nanos()
    ));
    #[cfg(test)]
    inject(fault, Fault::BeforeBackup)?;
    let snapshot = super::export::prepare_export(store)?;
    let saved = super::export::write_export(&snapshot, &backup, cancel, |_| {})?;
    drop(snapshot);
    #[cfg(test)]
    inject(fault, Fault::AfterBackup)?;
    check(cancel)?;
    let generation = store.activate_generation(Activation {
        #[cfg(test)]
        fault,
        stage: preview.staging,
        base: preview.generation,
        cursor: saved.cursor,
    })?;
    Ok(ImportReport { generation, backup })
}
pub(crate) fn activate(
    root: &Path,
    db: &rusqlite::Connection,
    gen_id: &str,
    candidate: Activation,
) -> Result<String, AppError> {
    use crate::storage::{
        generations::CONTROL_SCHEMA,
        migrations::{database, sql},
    };
    let cursor: i64 = db
        .query_row(
            "SELECT coalesce(max(sequence),0) FROM execution_events",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if gen_id != candidate.base || cursor != candidate.cursor {
        return Err(error(
            "stale_preview",
            "Пространство изменилось во время резервирования",
        ));
    }
    if db.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE status='running') OR EXISTS(SELECT 1 FROM attempts WHERE status IN ('prepared','running')) OR EXISTS(SELECT 1 FROM scheduler_queue)",[],|r|r.get::<_,bool>(0)).map_err(sql)?{return Err(error("active_tasks","Остановите активные задачи"))}
    let mut control = database(&root.join("control.sqlite"), CONTROL_SCHEMA, false)?;
    let tx = control.transaction().map_err(sql)?;
    let id: String = tx
        .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))
        .map_err(sql)?;
    let old = tx
        .query_row(
            "SELECT generation FROM active_workspace WHERE singleton=1",
            [],
            |r| r.get::<_, String>(0),
        )
        .map_err(sql)?;
    if old != gen_id {
        return Err(error("generation", "Активное пространство изменилось"));
    }
    let parent = root.join("workspaces");
    let dest = parent.join(&id);
    if dest.exists() {
        return Err(invalid());
    }
    fs::rename(candidate.stage.path(), &dest).map_err(io)?;
    let result = (|| {
        #[cfg(test)]
        inject(candidate.fault, Fault::AfterRename)?;
        File::open(&parent).and_then(|f| f.sync_all()).map_err(io)?;
        tx.execute(
            "INSERT OR REPLACE INTO pending_activation VALUES(1,?1,?2)",
            rusqlite::params![gen_id, id],
        )
        .map_err(sql)?;
        tx.execute(
            "UPDATE active_workspace SET generation=?1 WHERE singleton=1",
            [&id],
        )
        .map_err(sql)?;
        #[cfg(test)]
        inject(candidate.fault, Fault::BeforePointer)?;
        tx.commit().map_err(sql)
    })();
    // In case of an ambiguous I/O error at commit, keep both generations.
    result?;
    Ok(id)
}

#[derive(serde::Serialize)]
pub struct ProjectPath {
    id: String,
    name: String,
    folder: String,
}
impl ImportPreview {
    pub fn projects(&self) -> Result<Vec<ProjectPath>, AppError> {
        use crate::storage::migrations::sql;
        let db = rusqlite::Connection::open_with_flags(
            self.staging.path().join("workspace.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(sql)?;
        db.prepare("SELECT id,json_extract(config,'$.name'),json_extract(config,'$.folder') AS folder FROM projects WHERE folder IS NOT NULL ORDER BY id").map_err(sql)?.query_map([],|r|Ok(ProjectPath{id:r.get(0)?,name:r.get(1)?,folder:r.get(2)?})).map_err(sql)?.collect::<Result<Vec<_>,_>>().map_err(sql)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn faults_across_sync_backup_and_pointer_leave_the_active_generation_usable() {
        let cancel = AtomicBool::new(false);
        for fault in [
            Fault::StageSync,
            Fault::AfterSync,
            Fault::BeforeBackup,
            Fault::AfterBackup,
            Fault::AfterRename,
            Fault::BeforePointer,
        ] {
            let root = tempfile::tempdir().unwrap();
            let store = Store::open(root.path()).unwrap();
            let old = store.generation().to_string();
            let archive = root.path().join("valid.zip");
            super::super::export::write_export(
                &super::super::export::prepare_export(&store).unwrap(),
                &archive,
                &cancel,
                |_| {},
            )
            .unwrap();
            let preview = prepare_import(&store, &archive, &Default::default(), &cancel).unwrap();
            let consent = ConfirmedReplacement::confirm(preview.digest(), true).unwrap();
            let e = replace(
                &store,
                preview,
                &Default::default(),
                consent,
                &cancel,
                Some(fault),
            )
            .err()
            .unwrap();
            assert_eq!(e.code, "disk_full", "{fault:?}");
            if matches!(
                fault,
                Fault::AfterBackup | Fault::AfterRename | Fault::BeforePointer
            ) {
                let backup = std::fs::read_dir(root.path().join("backups"))
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                assert!(prepare_import(&store, &backup, &Default::default(), &cancel).is_ok());
            }
            drop(store);
            assert_eq!(
                Store::open(root.path()).unwrap().generation(),
                old,
                "{fault:?}"
            );
        }
    }
}
