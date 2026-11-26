//! Private, shared-object Git worktrees. Merge builds a fresh candidate before
//! swapping it into the manager; the user's working tree and index are read-only.
mod edits;
pub(crate) use edits::FileEdit;
mod snapshot;
use super::{cancellation::StopToken, protocol::error, sandbox::SandboxSpec};
use crate::domain::types::AppError;
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ffi::{CString, OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        io::{AsRawFd, FromRawFd},
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};
fn git_err() -> AppError {
    error(
        "git_workspace",
        "Не удалось подготовить изолированную рабочую копию Git",
    )
}
fn changed() -> AppError {
    error(
        "working_tree_changed",
        "Исходное дерево или индекс изменились",
    )
}
const MAX_LIST: u64 = 16 * 1024 * 1024;
const MAX_TREE: u64 = 512 * 1024 * 1024;
fn git(root: &Path, dir: Option<&Path>, args: &[&OsStr]) -> Result<Vec<u8>, AppError> {
    let mut cmd = Command::new("/usr/bin/git");
    cmd.current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.file.allow=always",
        ]);
    if let Some(dir) = dir {
        cmd.env("GIT_DIR", dir).env("GIT_WORK_TREE", root);
    }
    let mut child = cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| git_err())?;
    let mut bytes = Vec::new();
    let status = child
        .stdout
        .take()
        .unwrap()
        .take(MAX_LIST + 1)
        .read_to_end(&mut bytes);
    if status.is_err() || bytes.len() as u64 > MAX_LIST {
        let _ = child.kill();
        let _ = child.wait();
        return Err(git_err());
    }
    if !child.wait().map_err(|_| git_err())?.success() {
        return Err(git_err());
    }
    Ok(bytes)
}
fn args<'a>(s: &'a [&'a str]) -> Vec<&'a OsStr> {
    s.iter().map(OsStr::new).collect()
}
fn path_line(raw: Vec<u8>) -> Result<PathBuf, AppError> {
    let line = raw.strip_suffix(b"\n").ok_or_else(git_err)?;
    Ok(PathBuf::from(OsStr::from_bytes(line)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    digest: [u8; 32],
    mode: u32,
}
type Manifest = BTreeMap<PathBuf, Entry>;

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}
fn anchored(root: &File, rel: &Path) -> io::Result<File> {
    let path = CString::new(rel.as_os_str().as_bytes())?;
    // openat2 RESOLVE_BENEATH | NO_SYMLINKS | NO_XDEV. Inspect O_PATH before
    // opening for reading: no device, pipe or external symlink can be opened.
    let how = OpenHow {
        flags: (libc::O_PATH | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: 0x08 | 0x04 | 0x01,
    };
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            path.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let pinned = unsafe { File::from_raw_fd(fd as i32) };
    if !pinned.metadata()?.is_file() {
        return Err(io::Error::other("regular file required"));
    }
    File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))
}
#[derive(Debug)]
pub struct WorkArea {
    stop: StopToken,
    private_root: Option<std::sync::Arc<tempfile::TempDir>>,
    path: PathBuf,
    git_dir: PathBuf,
}
impl Drop for WorkArea {
    fn drop(&mut self) {
        if let Some(root) = &self.private_root
            && self.path.parent() == Some(root.path())
        {
            let _ = fs::remove_dir_all(&self.path);
            let _ = fs::remove_dir_all(&self.git_dir);
        }
    }
}
impl WorkArea {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub(crate) fn mount(&self, source: &SandboxSpec) -> Result<SandboxSpec, AppError> {
        if self.private_root.is_none() {
            return Err(git_err());
        }
        source.for_private_copy(&self.path)
    }
}
fn manifest(area: &WorkArea) -> Result<Manifest, AppError> {
    area.stop.check()?;
    let list = git(
        &area.path,
        Some(&area.git_dir),
        &args(&[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ]),
    )?;
    let fd = File::open(&area.path).map_err(|_| git_err())?;
    let mut entries = Manifest::new();
    let mut bytes = 0u64;
    let mut buf = [0u8; 32768];
    for raw in list.split(|&b| b == 0).filter(|p| !p.is_empty()) {
        area.stop.check()?;
        if entries.len() >= 100_000 {
            return Err(git_err());
        }
        let rel = PathBuf::from(OsString::from_vec(raw.to_vec()));
        if !rel
            .components()
            .all(|c| matches!(c,Component::Normal(part) if part!=".git"))
        {
            return Err(git_err());
        }
        let file = match anchored(&fd, &rel) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Err(git_err()),
        };
        let meta = file.metadata().map_err(|_| git_err())?;
        bytes = bytes
            .checked_add(meta.len())
            .filter(|n| *n <= MAX_TREE)
            .ok_or_else(git_err)?;
        let mut hash = Sha256::new();
        let mut input = (&file).take(meta.len());
        let mut read = 0;
        loop {
            area.stop.check()?;
            let n = input.read(&mut buf).map_err(|_| git_err())?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            read += n as u64;
        }
        let after = file.metadata().map_err(|_| git_err())?;
        if read != meta.len()
            || (meta.len(), meta.ctime(), meta.ctime_nsec())
                != (after.len(), after.ctime(), after.ctime_nsec())
        {
            return Err(changed());
        }
        entries.insert(
            rel,
            Entry {
                digest: hash.finalize().into(),
                mode: meta.mode() & 0o777,
            },
        );
    }
    Ok(entries)
}
struct SourceState {
    head: Vec<u8>,
    index: [u8; 32],
    files: Manifest,
}
impl SourceState {
    fn capture(area: &WorkArea) -> Result<Self, AppError> {
        area.stop.check()?;
        let head = git(
            &area.path,
            Some(&area.git_dir),
            &args(&["rev-parse", "--verify", "HEAD^{commit}"]),
        )?;
        let index = git(
            &area.path,
            Some(&area.git_dir),
            &args(&["ls-files", "--stage", "-v", "-z"]),
        )?;
        if index
            .split(|&b| b == 0)
            .any(|line| line.get(2..8) == Some(b"160000"))
        {
            return Err(git_err());
        }
        Ok(Self {
            head,
            index: Sha256::digest(&index).into(),
            files: manifest(area)?,
        })
    }
}
pub struct WorktreeManager {
    temp: std::sync::Arc<tempfile::TempDir>,
    source: WorkArea,
    baseline: SourceState,
    original: WorkArea,
    fork_files: Manifest,
    candidate: WorkArea,
    current: Manifest,
    serial: Cell<u64>,
    policy: SandboxSpec,
}
fn new_area(
    root: &std::sync::Arc<tempfile::TempDir>,
    head: &[u8],
    id: u64,
    stop: &StopToken,
) -> Result<WorkArea, AppError> {
    stop.check()?;
    let temp = root.path();
    let name = format!("w{id}");
    let path = temp.join(&name);
    let bare = temp.join("shared.git");
    let rev = OsStr::from_bytes(head.strip_suffix(b"\n").ok_or_else(git_err)?);
    git(
        temp,
        None,
        &[
            "--git-dir".as_ref(),
            bare.as_os_str(),
            "worktree".as_ref(),
            "add".as_ref(),
            "--no-checkout".as_ref(),
            "--detach".as_ref(),
            path.as_os_str(),
            rev,
        ],
    )?;
    let git_dir = bare.join("worktrees").join(name);
    let area = WorkArea {
        stop: stop.clone(),
        path,
        git_dir,
        private_root: Some(root.clone()),
    };
    git(
        &area.path,
        Some(&area.git_dir),
        &["read-tree".as_ref(), rev],
    )?;
    Ok(area)
}
fn copy_until(
    stop: &StopToken,
    mut input: impl Read,
    output: &mut impl io::Write,
) -> Result<u64, AppError> {
    const CHUNK: u64 = 1024 * 1024;
    let mut total = 0;
    loop {
        stop.check()?;
        let copied = io::copy(&mut (&mut input).take(CHUNK), output).map_err(|_| git_err())?;
        total += copied;
        if copied < CHUNK {
            return Ok(total);
        }
    }
}

fn copy_entry(from: &File, to: &WorkArea, rel: &Path, entry: &Entry) -> Result<(), AppError> {
    to.stop.check()?;
    let src = anchored(from, rel).map_err(|_| changed())?;
    let dest = to.path.join(rel);
    fs::create_dir_all(dest.parent().ok_or_else(git_err)?).map_err(|_| git_err())?;
    let mut out = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&dest)
        .map_err(|_| git_err())?;
    const FICLONE: libc::c_ulong = 0x40049409;
    if unsafe { libc::ioctl(out.as_raw_fd(), FICLONE, src.as_raw_fd()) } != 0 {
        let size = copy_until(&to.stop, src.take(MAX_TREE + 1), &mut out)?;
        if size > MAX_TREE {
            return Err(git_err());
        }
    }
    out.set_permissions(fs::Permissions::from_mode(entry.mode))
        .map_err(|_| git_err())
}
fn copy_manifest(from: &Path, to: &WorkArea, entries: &Manifest) -> Result<(), AppError> {
    let root = File::open(from).map_err(|_| git_err())?;
    for (rel, entry) in entries {
        copy_entry(&root, to, rel, entry)?;
    }
    Ok(())
}
impl WorktreeManager {
    pub fn open(project: &Path, policy: &SandboxSpec) -> Result<Self, AppError> {
        if !policy.writable {
            return Err(git_err());
        }
        Self::from_source(project, policy, &StopToken::default())
    }
    pub(crate) fn from_source(
        project: &Path,
        policy: &SandboxSpec,
        stop: &StopToken,
    ) -> Result<Self, AppError> {
        stop.check()?;
        let path = project.canonicalize().map_err(|_| git_err())?;
        if !policy.readable || policy.pin(&path).is_err() {
            return Err(git_err());
        }
        if path_line(git(&path, None, &args(&["rev-parse", "--show-toplevel"]))?)? != path {
            return Err(git_err());
        }
        let dir = path_line(git(
            &path,
            None,
            &args(&["rev-parse", "--absolute-git-dir"]),
        )?)?;
        let source = WorkArea {
            stop: stop.clone(),
            path,
            git_dir: dir,
            private_root: None,
        };
        let baseline = SourceState::capture(&source)?;
        let temp = std::sync::Arc::new(tempfile::tempdir().map_err(|_| git_err())?);
        git(
            temp.path(),
            None,
            &[
                "clone".as_ref(),
                "--quiet".as_ref(),
                "--bare".as_ref(),
                "--shared".as_ref(),
                "--".as_ref(),
                source.path.as_os_str(),
                "shared.git".as_ref(),
            ],
        )?;
        let original = new_area(&temp, &baseline.head, 0, stop)?;
        copy_manifest(&source.path, &original, &baseline.files)?;
        if manifest(&original)? != baseline.files {
            return Err(changed());
        }
        let candidate = new_area(&temp, &baseline.head, 1, stop)?;
        copy_manifest(&original.path, &candidate, &baseline.files)?;
        let current = baseline.files.clone();
        let manager = Self {
            temp,
            source,
            baseline,
            original,
            fork_files: current.clone(),
            candidate,
            current,
            serial: Cell::new(2),
            policy: policy.clone(),
        };
        manager.verify_source()?;
        Ok(manager)
    }
    pub(crate) fn verify_source(&self) -> Result<(), AppError> {
        self.source.stop.check()?;
        self.policy.pin(&self.source.path).map_err(|_| changed())?;
        if path_line(git(
            &self.source.path,
            None,
            &args(&["rev-parse", "--absolute-git-dir"]),
        )?)? != self.source.git_dir
        {
            return Err(changed());
        }
        let now = SourceState::capture(&self.source)?;
        if now.head != self.baseline.head
            || now.index != self.baseline.index
            || now.files != self.baseline.files
        {
            return Err(changed());
        }
        Ok(())
    }
    fn allocate(&self) -> Result<WorkArea, AppError> {
        let id = self.serial.get();
        self.serial.set(id.checked_add(1).ok_or_else(git_err)?);
        new_area(&self.temp, &self.baseline.head, id, &self.source.stop)
    }
    pub fn prepare(&self) -> Result<WorkArea, AppError> {
        self.verify_source()?;
        let area = self.allocate()?;
        copy_manifest(&self.original.path, &area, &self.fork_files)?;
        Ok(area)
    }
    pub fn candidate(&self) -> &Path {
        self.candidate.path()
    }
    pub fn merge(&mut self, area: &WorkArea) -> Result<(), AppError> {
        if area.path.parent() != Some(self.temp.path()) {
            return Err(git_err());
        }
        self.verify_source()?;
        let incoming = manifest(area)?;
        let all: BTreeSet<_> = self.fork_files.keys().chain(incoming.keys()).collect();
        let mut combined = self.current.clone();
        let mut updated = BTreeSet::new();
        for path in all {
            self.source.stop.check()?;
            let old = self.fork_files.get(path);
            let new = incoming.get(path);
            let current = self.current.get(path);
            if new == old {
                continue;
            }
            if current != old && current != new {
                return Err(error(
                    "merge_conflict",
                    "Два исполнителя изменили один файл",
                ));
            }
            if let Some(entry) = new {
                combined.insert(path.clone(), entry.clone());
                updated.insert(path.clone());
            } else {
                combined.remove(path);
            }
        }
        // Path ordering places a parent immediately before its first descendant.
        if combined
            .keys()
            .zip(combined.keys().skip(1))
            .any(|(file, next)| next.starts_with(file))
        {
            return Err(error(
                "merge_conflict",
                "Файл и каталог имеют один путь в объединённом дереве",
            ));
        }
        let merged = self.allocate()?;
        let from = File::open(&area.path).map_err(|_| git_err())?;
        let previous = File::open(&self.candidate.path).map_err(|_| git_err())?;
        for (path, entry) in &combined {
            copy_entry(
                if updated.contains(path) {
                    &from
                } else {
                    &previous
                },
                &merged,
                path,
                entry,
            )?;
        }
        if manifest(&merged)? != combined {
            return Err(changed());
        }
        self.verify_source()?;
        self.candidate = merged;
        self.current = combined;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_interrupts_a_single_large_copy() {
        struct Sink<'a> {
            stop: &'a StopToken,
            bytes: usize,
        }
        impl io::Write for Sink<'_> {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.bytes += buf.len();
                self.stop.cancel();
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let stop = StopToken::default();
        let mut sink = Sink {
            stop: &stop,
            bytes: 0,
        };
        let input = io::repeat(0).take(4 * 1024 * 1024);
        assert_eq!(
            copy_until(&stop, input, &mut sink).unwrap_err().code,
            "cancelled"
        );
        assert!((1..=1024 * 1024).contains(&sink.bytes));
    }
}
