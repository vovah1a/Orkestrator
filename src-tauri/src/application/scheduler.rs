//! Durable scheduling uses directory identities shared by aliases and Git worktrees.
use crate::domain::types::AppError;
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::Read,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

fn repository_error() -> AppError {
    AppError::new(
        "repository_unavailable",
        "folder",
        "Не удалось проверить рабочую папку или общий каталог Git",
    )
}

fn identity(path: &Path) -> Result<String, AppError> {
    let meta = fs::metadata(path).map_err(|_| repository_error())?;
    if !meta.is_dir() {
        return Err(repository_error());
    }
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

fn pointer(path: &Path, prefix: &[u8]) -> Result<PathBuf, AppError> {
    let mut bytes = Vec::new();
    if !fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return Err(repository_error());
    }
    File::open(path)
        .and_then(|f| f.take(8193).read_to_end(&mut bytes))
        .map_err(|_| repository_error())?;
    if bytes.len() > 8192 {
        return Err(repository_error());
    }
    let line = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let target = line
        .strip_prefix(prefix)
        .filter(|v| !v.is_empty() && !v.contains(&0) && !v.contains(&b'\n'))
        .ok_or_else(repository_error)?;
    Ok(path
        .parent()
        .ok_or_else(repository_error)?
        .join(OsStr::from_bytes(target)))
}

pub fn repository_keys(folder: &Path) -> Result<Vec<String>, AppError> {
    if !folder.is_absolute() {
        return Err(repository_error());
    }
    let folder = folder.canonicalize().map_err(|_| repository_error())?;
    let mut keys = vec![identity(&folder)?];
    for parent in folder.ancestors() {
        let marker = parent.join(".git");
        match fs::symlink_metadata(&marker) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(repository_error()),
            Ok(_) => {}
        }
        let git = if marker.is_dir() {
            marker
        } else {
            pointer(&marker, b"gitdir: ")?
        };
        let common = git.join("commondir");
        let common = match fs::symlink_metadata(&common) {
            Ok(_) => pointer(&common, b"")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => git,
            Err(_) => return Err(repository_error()),
        };
        keys.push(identity(parent)?);
        keys.push(identity(&common)?);
        break;
    }
    keys.sort();
    keys.dedup();
    Ok(keys)
}
