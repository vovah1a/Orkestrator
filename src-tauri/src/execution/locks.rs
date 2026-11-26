//! The supervisor keeps these advisory locks until it has reaped the process.
use std::{
    fs::{File, OpenOptions},
    io,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};

pub(crate) fn hold(paths: &[PathBuf]) -> io::Result<Vec<File>> {
    let mut locks = Vec::with_capacity(paths.len());
    for path in paths {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(0o600)
            .open(path)?;
        file.try_lock().map_err(io::Error::from)?;
        locks.push(file);
    }
    Ok(locks)
}
