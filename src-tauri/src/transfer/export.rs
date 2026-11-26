use super::{
    archive, check, error, invalid, io,
    manifest::{Manifest, Member},
    stream,
};
use crate::{
    domain::types::{AppError, ArtifactRef},
    storage::{Mutation, Store, migrations::sql},
};
use rusqlite::Connection;
use std::{
    collections::BTreeMap, ffi::CString, fs::File, io::Seek, os::unix::ffi::OsStrExt, path::Path,
    sync::atomic::AtomicBool,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

pub struct ExportSnapshot<'a> {
    store: &'a Store,
    temp: tempfile::TempDir,
    pin: String,
}
impl Drop for ExportSnapshot<'_> {
    fn drop(&mut self) {
        let _ = self.store.write(Mutation::ReleasePin(self.pin.clone()));
    }
}
pub fn prepare_export(store: &Store) -> Result<ExportSnapshot<'_>, AppError> {
    let temp = tempfile::tempdir().map_err(io)?;
    let pin = store.export_barrier(temp.path().join("workspace.sqlite"))?;
    let snapshot = ExportSnapshot { store, temp, pin };
    let db = Connection::open(snapshot.temp.path().join("workspace.sqlite")).map_err(sql)?;
    db.execute_batch(
        "PRAGMA journal_mode=DELETE; PRAGMA foreign_keys=ON; DELETE FROM snapshot_pins; VACUUM;",
    )
    .map_err(sql)?;
    Ok(snapshot)
}
/// Runs on the writer thread. No command can interleave between backup and pins.
pub(crate) fn barrier(db: &mut Connection, dest: &Path) -> Result<String, AppError> {
    db.backup(rusqlite::MAIN_DB, dest, rusqlite::backup::NO_PROGRESS)
        .map_err(sql)?;
    let tx = db.transaction().map_err(sql)?;
    let id: String = tx
        .query_row(
            "INSERT INTO snapshot_pins VALUES(lower(hex(randomblob(16)))) RETURNING id",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    tx.execute(
        "INSERT INTO pinned_objects SELECT ?1,digest FROM objects",
        [&id],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(id)
}
fn strings(db: &Connection, query: &str) -> Result<Vec<String>, AppError> {
    db.prepare(query)
        .map_err(sql)?
        .query_map([], |r| r.get(0))
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)
}
fn available(dir: &Path) -> Result<u64, AppError> {
    let path = CString::new(dir.as_os_str().as_bytes()).map_err(|_| invalid())?;
    let mut out = std::mem::MaybeUninit::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), out.as_mut_ptr()) } != 0 {
        return Err(io(std::io::Error::last_os_error()));
    }
    let fs = unsafe { out.assume_init() };
    Ok(fs.f_bavail.saturating_mul(fs.f_frsize))
}
pub fn write_export(
    s: &ExportSnapshot,
    dest: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> Result<Manifest, AppError> {
    check(cancel)?;
    let dir = dest.parent().ok_or_else(invalid)?;
    let path = s.temp.path().join("workspace.sqlite");
    let db = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(sql)?;
    let bytes = path.metadata().map_err(io)?.len();
    let (object_bytes, num): (i64, i64) = db
        .query_row(
            "SELECT coalesce(sum(size_bytes),0),count(*) FROM objects",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(sql)?;
    let estimate = bytes
        .saturating_add(object_bytes as u64)
        .saturating_add((num as u64 + 2).saturating_mul(1024));
    if available(dir)? < estimate {
        return Err(error(
            "disk_full",
            "Недостаточно свободного места для архива",
        ));
    }
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
    let mut zip = ZipWriter::new(temp.as_file_mut());
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .unix_permissions(0o600)
        .large_file(true);
    let mut files = Vec::new();
    zip.start_file(
        "workspace.sqlite",
        options
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1)),
    )
    .map_err(archive)?;
    let mut src = File::open(&path).map_err(io)?;
    let (size, sha256) = stream(&mut src, &mut zip, bytes, cancel, &mut progress)?;
    files.push(Member {
        path: "workspace.sqlite".into(),
        size,
        sha256,
    });
    let mut done = size;
    let mut stmt = db
        .prepare("SELECT digest,size_bytes FROM objects ORDER BY digest")
        .map_err(sql)?;
    let mut rows = stmt.query([]).map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        check(cancel)?;
        let object = ArtifactRef {
            digest: row.get(0).map_err(sql)?,
            size_bytes: row.get::<_, i64>(1).map_err(sql)? as u64,
        };
        let name = format!("objects/{}", object.digest);
        let mut src = s.store.objects().open_sized(&object)?;
        zip.start_file(name.as_str(), options).map_err(archive)?;
        let (size, sha256) = stream(&mut src, &mut zip, object.size_bytes, cancel, |n| {
            progress(done + n)
        })?;
        if sha256 != object.digest || size != object.size_bytes {
            return Err(invalid());
        }
        done += size;
        files.push(Member {
            path: name,
            size,
            sha256,
        });
    }
    let mut counts = BTreeMap::new();
    for table in [
        "projects",
        "tasks",
        "messages",
        "attempts",
        "objects",
        "usage_records",
        "artifact_versions",
        "decisions",
    ] {
        counts.insert(
            table.to_string(),
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .map_err(sql)?,
        );
    }
    let manifest = Manifest {
        format: 1,
        schema: db
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(sql)?,
        app_version: env!("CARGO_PKG_VERSION").into(),
        generation: s.store.generation().into(),
        cursor: db
            .query_row(
                "SELECT coalesce(max(sequence),0) FROM execution_events",
                [],
                |r| r.get(0),
            )
            .map_err(sql)?,
        created_ms: db
            .query_row(
                "SELECT cast(unixepoch('subsec')*1000 AS INTEGER)",
                [],
                |r| r.get(0),
            )
            .map_err(sql)?,
        counts,
        files,
        external_projects: strings(
            &db,
            "SELECT DISTINCT json_extract(config,'$.folder') AS folder FROM projects WHERE folder IS NOT NULL ORDER BY folder",
        )?,
        required_cli: strings(
            &db,
            "SELECT DISTINCT json_extract(config,'$.command') AS cmd FROM connections WHERE cmd IS NOT NULL ORDER BY cmd",
        )?,
    };
    zip.start_file(
        "manifest.json",
        options.compression_method(CompressionMethod::Deflated),
    )
    .map_err(archive)?;
    serde_json::to_writer(&mut zip, &manifest).map_err(|_| invalid())?;
    zip.finish().map_err(archive)?.sync_all().map_err(io)?;
    temp.as_file_mut().rewind().map_err(io)?;
    let mut verify = ZipArchive::new(temp.as_file_mut()).map_err(archive)?;
    if verify.len() != manifest.files.len() + 1 {
        return Err(invalid());
    }
    for member in &manifest.files {
        let mut input = verify.by_name(&member.path).map_err(archive)?;
        let (size, sum) = stream(
            &mut input,
            &mut std::io::sink(),
            member.size,
            cancel,
            |_| {},
        )?;
        if member.size != size || member.sha256 != sum {
            return Err(invalid());
        }
    }
    let mut input = verify.by_name("manifest.json").map_err(archive)?;
    let saved: Manifest = serde_json::from_reader(&mut input).map_err(|_| invalid())?;
    if saved != manifest {
        return Err(invalid());
    }
    drop(input);
    drop(verify);
    check(cancel)?;
    temp.persist_noclobber(dest).map_err(|e| io(e.error))?;
    File::open(dir).and_then(|f| f.sync_all()).map_err(io)?;
    Ok(manifest)
}
