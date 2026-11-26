//! Model output is data. Apply it only after the CLI exits, in its unpublished
//! private area. Failure drops the whole area before it can enter the merge.
use super::*;
use serde::Deserialize;
use std::io::Write;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum FileEdit {
    Write { path: String, content: String },
    Delete { path: String },
}

fn invalid() -> AppError {
    error(
        "invalid_edits",
        "Изменения не применимы к выделенной рабочей копии",
    )
}

fn parent_for(root: &File, path: &Path, create: bool) -> io::Result<File> {
    let mut dir = root.try_clone()?;
    for part in path.components() {
        let entry =
            PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(part.as_os_str());
        if create {
            match fs::create_dir(&entry) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(entry)?;
    }
    Ok(dir)
}

impl WorkArea {
    pub(crate) fn apply_edits(
        &self,
        sandbox: &SandboxSpec,
        edits: &[FileEdit],
    ) -> Result<(), AppError> {
        let roots = sandbox.edit_roots.as_ref().ok_or_else(invalid)?;
        if self.private_root.is_none()
            || !sandbox.private_copy
            || !sandbox.codex_transport
            || sandbox.writable
            || edits.len() > 256
        {
            return Err(invalid());
        }
        let root = sandbox.pin(&self.path).map_err(|_| invalid())?;
        let before = manifest(self)?;
        let mut seen = BTreeSet::new();
        for edit in edits {
            self.stop.check()?;
            let (path, content) = match edit {
                FileEdit::Write { path, content } => (path, Some(content)),
                FileEdit::Delete { path } => (path, None),
            };
            if path
                .split('/')
                .any(|part| matches!(part, "" | "." | ".." | ".git") || part.contains('\0'))
            {
                return Err(invalid());
            }
            let path = Path::new(path);
            if !seen.insert(path)
                || (!roots.is_empty() && !roots.iter().any(|r| path.starts_with(r)))
            {
                return Err(invalid());
            }
            let parent = parent_for(&root, path.parent().ok_or_else(invalid)?, content.is_some())
                .map_err(|_| invalid())?;
            let dir = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()));
            let target = dir.join(path.file_name().ok_or_else(invalid)?);
            let mode = match target.symlink_metadata() {
                Ok(meta) if meta.is_file() => meta.mode() & 0o777,
                Err(e) if content.is_some() && e.kind() == io::ErrorKind::NotFound => 0o644,
                _ => return Err(invalid()),
            };
            if let Some(text) = content {
                let mut tmp = tempfile::NamedTempFile::new_in(&dir).map_err(|_| invalid())?;
                tmp.write_all(text.as_bytes()).map_err(|_| invalid())?;
                tmp.as_file()
                    .set_permissions(fs::Permissions::from_mode(mode))
                    .map_err(|_| invalid())?;
                tmp.persist(target).map_err(|_| invalid())?;
            } else {
                fs::remove_file(target).map_err(|_| invalid())?;
            }
        }
        let result = manifest(self)?;
        // A change to ignore rules can also hide an existing untracked file.
        // Only explicitly submitted paths may change in the published manifest.
        if before
            .keys()
            .chain(result.keys())
            .any(|path| !seen.contains(path.as_path()) && before.get(path) != result.get(path))
        {
            return Err(invalid());
        }
        if edits
            .iter()
            .any(|e| matches!(e, FileEdit::Write{path,..} if !result.contains_key(Path::new(path))))
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &str) -> FileEdit {
        FileEdit::Write {
            path: path.into(),
            content: "new\n".into(),
        }
    }

    #[test]
    fn codex_edits_are_limited_to_the_admitted_private_area() {
        let src = tempfile::tempdir().unwrap();
        let root = src.path();
        git(root, None, &args(&["init", "-q"])).unwrap();
        git(
            root,
            None,
            &args(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "commit",
                "--allow-empty",
                "-qm",
                "baseline",
            ]),
        )
        .unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/old"), "original").unwrap();
        let catalog: crate::domain::types::Catalog = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/domain/catalog.json"
        ))
        .unwrap();
        let mut policy =
            crate::execution::sandbox::compile(&catalog.projects[0].policy, root).unwrap();
        policy.codex_transport = true;
        policy.writable = false;
        policy.edit_roots = Some(vec![PathBuf::from("src")]);
        let mut manager =
            WorktreeManager::from_source(root, &policy, &StopToken::default()).unwrap();
        let area = manager.prepare().unwrap();
        let mounted = area.mount(&policy).unwrap();
        assert!(area.apply_edits(&policy, &[write("src/no")]).is_err());
        for name in [
            "/other",
            "src/../other",
            "src/.git/config",
            "other",
            "src//f",
        ] {
            assert!(area.apply_edits(&mounted, &[write(name)]).is_err());
        }
        std::os::unix::fs::symlink(root, area.path.join("src/link")).unwrap();
        assert!(
            area.apply_edits(&mounted, &[write("src/link/outside")])
                .is_err()
        );
        fs::remove_file(area.path.join("src/link")).unwrap();
        assert!(!root.join("outside").exists());
        let mut reader = mounted.clone();
        reader.edit_roots = None;
        assert!(area.apply_edits(&reader, &[write("src/no")]).is_err());
        area.apply_edits(
            &mounted,
            &[
                write("src/nested/new"),
                FileEdit::Delete {
                    path: "src/old".into(),
                },
            ],
        )
        .unwrap();
        manager.merge(&area).unwrap();
        assert_eq!(
            fs::read(manager.candidate().join("src/nested/new")).unwrap(),
            b"new\n"
        );
        assert!(!manager.candidate().join("src/old").exists());
        assert_eq!(fs::read(root.join("src/old")).unwrap(), b"original");
        assert!(!root.join("src/nested").exists());
    }
}
