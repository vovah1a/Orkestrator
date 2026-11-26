//! Filesystem and network policy for a Linux child with one project mount.
use super::protocol::error;
use crate::domain::types::{AppError, EffectivePlan, ProjectPolicy};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxSpec {
    pub(crate) directory: PathBuf,
    #[serde(default)]
    pub(crate) codex_transport: bool,
    #[serde(default)]
    pub(crate) kimi_transport: bool,
    device: u64,
    inode: u64,
    pub(crate) readable: bool,
    pub(crate) writable: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) private_copy: bool,
    /// Relative paths eligible for returned edits. None means no edits; an
    /// empty list covers the admitted project. The CLI mount stays read-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) edit_roots: Option<Vec<PathBuf>>,
    pub(crate) network: bool,
}

fn denied() -> AppError {
    error(
        "sandbox_policy",
        "Запрошенная рабочая папка или операция недоступна при текущих ограничениях",
    )
}
fn canonical(path: &Path) -> Result<PathBuf, AppError> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(denied());
    }
    fs::canonicalize(path).map_err(|_| denied())
}
fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

pub fn build_sandbox(plan: &EffectivePlan, directory: &Path) -> Result<SandboxSpec, AppError> {
    if !plan.runnable {
        return Err(denied());
    }
    compile(&plan.policy, directory)
}
pub(crate) fn compile(policy: &ProjectPolicy, directory: &Path) -> Result<SandboxSpec, AppError> {
    if !policy.commands {
        return Err(denied());
    }
    let canonical_dir = canonical(directory)?;
    // The single-mount backend cannot mask protected children of that mount.
    // Never expose a broader parent in order to satisfy a narrower allow-list.
    for protected in &policy.protected_folders {
        let raw = Path::new(protected);
        let path = canonical(raw)?;
        if overlaps(directory, raw)
            || overlaps(&canonical_dir, &path)
            || overlaps(Path::new("/usr"), &path)
        {
            return Err(denied());
        }
    }
    if let Some(allowed) = &policy.allowed_folders {
        let mut found = false;
        for allowed in allowed {
            if canonical_dir.starts_with(canonical(Path::new(allowed))?) {
                found = true;
                break;
            }
        }
        if !found {
            return Err(denied());
        }
    }
    if ["/usr", "/proc", "/dev", "/run", "/sys", "/etc"]
        .iter()
        .any(|v| overlaps(Path::new(v), &canonical_dir))
        || (!policy.read_files && policy.write_files)
    {
        return Err(denied());
    }
    let m = canonical_dir.metadata().map_err(|_| denied())?;
    if !m.is_dir() {
        return Err(denied());
    }
    Ok(SandboxSpec {
        directory: canonical_dir,
        codex_transport: false,
        kimi_transport: false,
        device: m.dev(),
        inode: m.ino(),
        readable: policy.read_files,
        writable: policy.write_files,
        private_copy: false,
        edit_roots: None,
        network: policy.external_network,
    })
}

impl SandboxSpec {
    pub(crate) fn accepts_changes(&self) -> bool {
        self.writable || self.edit_roots.is_some()
    }
    pub(super) fn for_private_copy(&self, path: &Path) -> Result<Self, AppError> {
        let mut copy = self.clone();
        let meta = path.symlink_metadata().map_err(|_| denied())?;
        if !meta.is_dir() || !self.readable {
            return Err(denied());
        }
        copy.directory = path.into();
        copy.device = meta.dev();
        copy.inode = meta.ino();
        copy.private_copy = true;
        Ok(copy)
    }
    pub(super) fn pin(&self, cwd: &Path) -> io::Result<File> {
        if self.directory != cwd {
            return Err(io::Error::other("workspace changed"));
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(cwd)?;
        let m = file.metadata()?;
        if (self.device, self.inode) != (m.dev(), m.ino()) {
            return Err(io::Error::other("workspace replaced"));
        }
        Ok(file)
    }
}

pub(crate) const NETWORK_FILES: [&str; 4] = [
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/nsswitch.conf",
    "/etc/ssl/certs/ca-certificates.crt",
];
pub(crate) fn codex_auth_path() -> Option<PathBuf> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")))?;
    Some(home.join("auth.json"))
}
impl SandboxSpec {
    pub(crate) fn enable_transport(
        &mut self,
        policy: &ProjectPolicy,
        kimi: bool,
    ) -> Result<(), AppError> {
        if !self.network {
            return Err(error("network", "CLI требует доступа к провайдеру"));
        }
        let auth = (if kimi {
            super::adapters::kimi::auth_path()
        } else {
            codex_auth_path()
        })
        .ok_or_else(|| error("auth", "Не найдена штатная авторизация Codex"))?;
        for raw in &policy.protected_folders {
            let protected = canonical(Path::new(raw))?;
            for file in NETWORK_FILES
                .iter()
                .map(PathBuf::from)
                .chain(std::iter::once(auth.clone()))
            {
                if overlaps(&protected, &file)
                    || file
                        .canonicalize()
                        .is_ok_and(|actual| overlaps(&protected, &actual))
                {
                    return Err(denied());
                }
            }
        }
        self.codex_transport = !kimi;
        self.kimi_transport = kimi;
        self.writable = false;
        Ok(())
    }
}
