//! Identify the exact local tree exposed to a development attempt. Paths are
//! relative to pinned directory descriptors. No file contents enter logs or IPC.
use crate::domain::types::AppError;
use crate::execution::{cancellation::StopToken, protocol::error, sandbox::SandboxSpec};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File, Metadata, OpenOptions},
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
};

fn unavailable() -> AppError {
    error(
        "code_state_unavailable",
        "Не удалось однозначно проверить состояние файлов проекта",
    )
}
fn changed() -> AppError {
    error("code_changed", "Рабочая копия изменилась во время проверки")
}
fn identity(m: &Metadata) -> [u64; 7] {
    [
        m.dev(),
        m.ino(),
        m.mode() as u64,
        m.len(),
        m.ctime() as u64,
        m.ctime_nsec() as u64,
        m.nlink(),
    ]
}
struct Tree<'a> {
    stop: &'a StopToken,
    hash: Sha256,
    entries: usize,
    bytes: u64,
    device: u64,
    buffer: [u8; 32768],
}
impl Tree<'_> {
    fn visit(&mut self, file: &File, name: &OsStr, depth: usize) -> Result<(), AppError> {
        self.stop.check()?;
        let meta = file.metadata().map_err(|_| unavailable())?;
        if depth > 64 || meta.dev() != self.device {
            return Err(unavailable());
        }
        let stamp = identity(&meta);
        self.hash
            .update((name.as_bytes().len() as u64).to_le_bytes());
        self.hash.update(name.as_bytes());
        for value in stamp {
            self.hash.update(value.to_le_bytes());
        }
        if meta.is_dir() {
            let dir = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
            let mut names = Vec::new();
            for entry in fs::read_dir(&dir).map_err(|_| unavailable())? {
                self.stop.check()?;
                self.entries += 1;
                if self.entries > 100_000 {
                    return Err(unavailable());
                }
                names.push(entry.map_err(|_| unavailable())?.file_name());
            }
            names.sort_unstable();
            self.hash.update((names.len() as u64).to_le_bytes());
            for name in names {
                // Inspect using O_PATH first, so even opening a device or FIFO
                // for reading cannot have side effects.
                let child = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
                    .open(dir.join(&name))
                    .map_err(|_| unavailable())?;
                self.visit(&child, &name, depth + 1)?;
            }
        } else if meta.is_file() {
            self.bytes = self.bytes.checked_add(meta.len()).ok_or_else(unavailable)?;
            if self.bytes > 512 * 1024 * 1024 {
                return Err(unavailable());
            }
            let mut content = File::open(format!("/proc/self/fd/{}", file.as_raw_fd()))
                .map_err(|_| unavailable())?
                .take(meta.len());
            let mut count = 0;
            loop {
                self.stop.check()?;
                let n = content.read(&mut self.buffer).map_err(|_| unavailable())?;
                if n == 0 {
                    break;
                }
                self.hash.update(&self.buffer[..n]);
                count += n as u64;
            }
            if count != meta.len() {
                return Err(changed());
            }
        } else {
            return Err(unavailable());
        }
        if identity(&file.metadata().map_err(|_| unavailable())?) != stamp {
            return Err(changed());
        }
        Ok(())
    }
}
impl SandboxSpec {
    pub(crate) async fn code_state_async(
        &self,
        cwd: &Path,
        stop: &StopToken,
    ) -> Result<String, AppError> {
        let sandbox = self.clone();
        let cwd = cwd.to_owned();
        let stop = stop.clone();
        tokio::task::spawn_blocking(move || sandbox.code_state_until(&cwd, &stop))
            .await
            .map_err(|_| unavailable())?
    }
    pub fn code_state(&self, cwd: &Path) -> Result<String, AppError> {
        self.code_state_until(cwd, &StopToken::default())
    }

    pub(crate) fn code_state_until(
        &self,
        cwd: &Path,
        stop: &StopToken,
    ) -> Result<String, AppError> {
        stop.check()?;
        if !self.readable {
            return Err(unavailable());
        }
        let root = self
            .pin(&cwd.canonicalize().map_err(|_| unavailable())?)
            .map_err(|_| changed())?;
        let mut tree = Tree {
            stop,
            hash: Sha256::new(),
            entries: 0,
            bytes: 0,
            device: root.metadata().map_err(|_| unavailable())?.dev(),
            buffer: [0; 32768],
        };
        tree.visit(&root, OsStr::new(""), 0)?;
        Ok(tree
            .hash
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }
}
