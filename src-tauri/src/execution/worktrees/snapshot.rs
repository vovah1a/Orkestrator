//! A portable candidate contains only the delta from the user's Git tree.
//! The baseline includes HEAD, the index and dirty/untracked file contents.
use super::*;
use crate::{domain::types::ArtifactRef, storage::objects::ObjectStore};
use serde::{Deserialize, Serialize};
use std::io::{Seek, Write};
use zip::{
    CompressionMethod, ZipArchive, ZipWriter, unstable::read::ZipIterable, write::SimpleFileOptions,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delta {
    baseline: [u8; 32],
    result: [u8; 32],
    // Unix path bytes, with None for a deletion and permission bits for a file.
    files: Vec<(Vec<u8>, Option<u32>)>,
}

impl SourceState {
    fn digest(&self, files: &Manifest) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(&self.head);
        hash.update(self.index);
        for (path, entry) in files {
            let name = path.as_os_str().as_bytes();
            hash.update((name.len() as u64).to_le_bytes());
            hash.update(name);
            hash.update(entry.mode.to_le_bytes());
            hash.update(entry.digest);
        }
        hash.finalize().into()
    }
}

impl WorktreeManager {
    /// Bounded evidence from the verified merged version for a read-only model.
    pub(crate) fn review_changes(&self) -> Result<serde_json::Value, AppError> {
        let paths: BTreeSet<_> = self
            .baseline
            .files
            .keys()
            .chain(self.current.keys())
            .collect();
        let root = File::open(self.candidate()).map_err(|_| git_err())?;
        let mut entries = Vec::new();
        let mut remaining = 64 * 1024;
        let mut changed = 0;
        for path in paths {
            self.source.stop.check()?;
            let old = self.baseline.files.get(path);
            let new = self.current.get(path);
            if old == new {
                continue;
            }
            changed += 1;
            if entries.len() == 128 {
                continue;
            }
            let mut entry = serde_json::json!({"path":path.to_string_lossy(),"before":old.map(|e| &e.digest),"after":new.map(|e| &e.digest)});
            if let Some(new) = new {
                let file = anchored(&root, path).map_err(|_| git_err())?;
                let len = file.metadata().map_err(|_| git_err())?.len();
                entry["bytes"] = len.into();
                entry["mode"] = new.mode.into();
                if len <= remaining && len <= 32 * 1024 {
                    let mut bytes = Vec::new();
                    file.take(len + 1)
                        .read_to_end(&mut bytes)
                        .map_err(|_| git_err())?;
                    remaining -= len;
                    if let Ok(text) = String::from_utf8(bytes)
                        && !text.contains('\0')
                    {
                        entry["text"] = text.into();
                    }
                }
            }
            entries.push(entry);
        }
        Ok(serde_json::json!({"changedFiles":changed,"files":entries}))
    }
    pub(crate) fn save(&self, objects: &ObjectStore) -> Result<ArtifactRef, AppError> {
        self.verify_source()?;
        let paths: BTreeSet<_> = self
            .baseline
            .files
            .keys()
            .chain(self.current.keys())
            .collect();
        let changes = paths
            .into_iter()
            .filter(|p| self.baseline.files.get(*p) != self.current.get(*p));
        let delta = Delta {
            baseline: self.baseline.digest(&self.baseline.files),
            result: self.baseline.digest(&self.current),
            files: changes
                .map(|p| {
                    (
                        p.as_os_str().as_bytes().to_vec(),
                        self.current.get(p).map(|e| e.mode),
                    )
                })
                .collect(),
        };
        let description = serde_json::to_vec(&delta).map_err(|_| git_err())?;
        if description.len() as u64 > MAX_LIST {
            return Err(git_err());
        }
        let mut temp = tempfile::tempfile().map_err(|_| git_err())?;
        let mut zip = ZipWriter::new(&mut temp);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        zip.start_file("changes.json", options)
            .map_err(|_| git_err())?;
        zip.write_all(&description).map_err(|_| git_err())?;
        let root = File::open(self.candidate()).map_err(|_| git_err())?;
        for (i, (raw, mode)) in delta.files.iter().enumerate() {
            self.source.stop.check()?;
            if mode.is_some() {
                let path = Path::new(OsStr::from_bytes(raw));
                let file = anchored(&root, path).map_err(|_| git_err())?;
                zip.start_file(format!("files/{i}"), options)
                    .map_err(|_| git_err())?;
                copy_until(&self.source.stop, file, &mut zip)?;
            }
        }
        zip.finish().map_err(|_| git_err())?;
        temp.rewind().map_err(|_| git_err())?;
        objects.put_until(&mut temp, || self.source.stop.check())
    }

    pub(crate) fn restore(
        &mut self,
        objects: &ObjectStore,
        reference: &ArtifactRef,
    ) -> Result<(), AppError> {
        if reference.size_bytes > MAX_TREE + 2 * MAX_LIST {
            return Err(git_err());
        }
        let mut file = objects.read_until(reference, || self.source.stop.check())?;
        let entries = ZipIterable::try_new(&mut file, Default::default())
            .map_err(|_| git_err())?
            .len();
        if !(1..=100_001).contains(&entries) {
            return Err(git_err());
        }
        let mut zip = ZipArchive::new(file).map_err(|_| git_err())?;
        let header = zip.by_name("changes.json").map_err(|_| git_err())?;
        if header.size() > MAX_LIST || header.compression() != CompressionMethod::Stored {
            return Err(git_err());
        }
        let delta: Delta =
            serde_json::from_reader(header.take(MAX_LIST + 1)).map_err(|_| git_err())?;
        if delta.baseline != self.baseline.digest(&self.baseline.files) {
            return Err(changed());
        }
        if delta.files.len() > 200_000
            || entries
                != 1 + delta
                    .files
                    .iter()
                    .filter(|(_, mode)| mode.is_some())
                    .count()
        {
            return Err(git_err());
        }
        let area = self.allocate()?;
        let mut unchanged = self.baseline.files.clone();
        let mut seen = BTreeSet::new();
        let mut total = 0;
        for (i, (raw, mode)) in delta.files.into_iter().enumerate() {
            self.source.stop.check()?;
            let path = PathBuf::from(OsString::from_vec(raw));
            if path.as_os_str().is_empty()
                || !path
                    .components()
                    .all(|c| matches!(c, Component::Normal(s) if s != ".git"))
                || !seen.insert(path.clone())
            {
                return Err(git_err());
            }
            unchanged.remove(&path);
            if let Some(mode) = mode {
                let entry = zip.by_name(&format!("files/{i}")).map_err(|_| git_err())?;
                if mode > 0o777
                    || entry.compression() != CompressionMethod::Stored
                    || entry.size() > MAX_TREE - total
                {
                    return Err(git_err());
                }
                total += entry.size();
                let dest = area.path.join(path);
                fs::create_dir_all(dest.parent().ok_or_else(git_err)?).map_err(|_| git_err())?;
                let mut out = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(dest)
                    .map_err(|_| git_err())?;
                let size = entry.size();
                if copy_until(&self.source.stop, entry.take(size + 1), &mut out)? != size {
                    return Err(git_err());
                }
                out.set_permissions(fs::Permissions::from_mode(mode))
                    .map_err(|_| git_err())?;
            }
        }
        copy_manifest(&self.original.path, &area, &unchanged)?;
        let restored = manifest(&area)?;
        if self.baseline.digest(&restored) != delta.result {
            return Err(changed());
        }
        let candidate = self.allocate()?;
        copy_manifest(&area.path, &candidate, &restored)?;
        self.verify_source()?;
        self.current = restored.clone();
        self.fork_files = restored;
        self.original = area;
        self.candidate = candidate;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        plan::resolve_plan,
        types::{Catalog, TaskConfig},
    };
    use crate::execution::sandbox::build_sandbox;

    #[test]
    fn version_restores_binary_modes_deletions_and_refuses_a_changed_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let db = tempfile::tempdir().unwrap();
        let objects = ObjectStore::open(db.path()).unwrap();
        git(root, None, &args(&["init", "-q"])).unwrap();
        fs::write(root.join("tracked"), b"old").unwrap();
        git(root, None, &args(&["add", "tracked"])).unwrap();
        git(
            root,
            None,
            &args(&[
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "user.name=test",
                "commit",
                "-qm",
                "baseline",
            ]),
        )
        .unwrap();
        fs::write(root.join("tracked"), b"dirty").unwrap();
        let cat: Catalog = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/domain/catalog.json"
        ))
        .unwrap();
        let cfg: TaskConfig = serde_json::from_value(serde_json::json!({"projectId":"demo-development","workflowId":"development","modeId":"quality"})).unwrap();
        let policy = build_sandbox(&resolve_plan(&cat, &cfg).unwrap(), root).unwrap();
        let name = OsStr::from_bytes(b"binary-\xff");
        let version = {
            let mut writer = WorktreeManager::open(root, &policy).unwrap();
            let fork = writer.prepare().unwrap();
            fs::remove_file(fork.path().join("tracked")).unwrap();
            let binary = fork.path().join(name);
            fs::write(&binary, [0xff, 0x00, 0x01]).unwrap();
            fs::set_permissions(binary, fs::Permissions::from_mode(0o750)).unwrap();
            writer.merge(&fork).unwrap();
            writer.save(&objects).unwrap()
        };
        let mut reopened = WorktreeManager::open(root, &policy).unwrap();
        reopened.restore(&objects, &version).unwrap();
        let review = reopened.review_changes().unwrap();
        assert_eq!(review["changedFiles"], 2);
        let entries = review["files"].as_array().unwrap();
        assert!(
            entries
                .iter()
                .any(|e| e["path"] == "tracked" && e["after"].is_null())
        );
        assert!(
            entries
                .iter()
                .any(|e| e["bytes"] == 3 && !e["after"].is_null() && e.get("text").is_none())
        );
        let next = reopened.prepare().unwrap();
        assert!(!next.path().join("tracked").exists());
        let binary = next.path().join(name);
        assert_eq!(fs::read(&binary).unwrap(), [0xff, 0x00, 0x01]);
        assert_eq!(fs::metadata(&binary).unwrap().mode() & 0o777, 0o750);
        // The next writer can edit the preceding version as its fork point.
        fs::write(binary, b"next").unwrap();
        reopened.merge(&next).unwrap();
        assert_eq!(fs::read(reopened.candidate().join(name)).unwrap(), b"next");
        assert_eq!(fs::read(root.join("tracked")).unwrap(), b"dirty");
        git(root, None, &args(&["add", "tracked"])).unwrap();
        let mut different_index = WorktreeManager::open(root, &policy).unwrap();
        assert_eq!(
            different_index
                .restore(&objects, &version)
                .unwrap_err()
                .code,
            "working_tree_changed"
        );
    }
}
