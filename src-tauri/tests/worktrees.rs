mod support;
use orkestrator::{
    domain::{
        plan::resolve_plan,
        types::{Catalog, TaskConfig},
    },
    execution::{sandbox::build_sandbox, worktrees::WorktreeManager},
};
use std::{fs, path::Path, process::Command};
fn git(root: &Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .current_dir(root)
            .args(args)
            .status()
            .unwrap()
            .success()
    );
}
fn policy(path: &Path) -> orkestrator::execution::sandbox::SandboxSpec {
    let catalog: Catalog = support::fixture("domain/catalog.json");
    let cfg:TaskConfig=serde_json::from_value(serde_json::json!({"projectId":"demo-development","workflowId":"development","modeId":"quality"})).unwrap();
    build_sandbox(&resolve_plan(&catalog, &cfg).unwrap(), path).unwrap()
}
#[test]
fn isolated_worktrees_keep_dirty_inputs_and_reject_conflicting_merges() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("tracked"), "HEAD").unwrap();
    git(root, &["add", "--", "tracked"]);
    git(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "baseline",
        ],
    );
    fs::write(root.join("tracked"), "dirty").unwrap();
    fs::write(root.join("new"), "untracked").unwrap();
    let mut manager = WorktreeManager::open(root, &policy(root)).unwrap();
    let a = manager.prepare().unwrap();
    let b = manager.prepare().unwrap();
    assert_eq!(fs::read(a.path().join("tracked")).unwrap(), b"dirty");
    assert_eq!(fs::read(b.path().join("new")).unwrap(), b"untracked");
    fs::write(a.path().join("tracked"), "first").unwrap();
    fs::write(b.path().join("tracked"), "second").unwrap();
    manager.merge(&a).unwrap();
    assert_eq!(
        fs::read(manager.candidate().join("tracked")).unwrap(),
        b"first"
    );
    assert_eq!(manager.merge(&b).unwrap_err().code, "merge_conflict");
    assert_eq!(fs::read(root.join("tracked")).unwrap(), b"dirty");
    fs::write(root.join("new"), "user edit").unwrap();
    assert_eq!(manager.merge(&a).unwrap_err().code, "working_tree_changed");
    assert_eq!(fs::read(root.join("new")).unwrap(), b"user edit");
}
#[test]
fn ordinary_directory_cannot_become_a_parallel_git_work_area() {
    let p = tempfile::tempdir().unwrap();
    assert!(WorktreeManager::open(p.path(), &policy(p.path())).is_err());
}

#[test]
fn disjoint_addition_and_deletion_merge_and_old_candidate_is_released() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("gone"), "base").unwrap();
    git(root, &["add", "--", "gone"]);
    git(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=f@invalid.test",
            "commit",
            "-qm",
            "base",
        ],
    );
    let mut manager = WorktreeManager::open(root, &policy(root)).unwrap();
    let first = manager.prepare().unwrap();
    let second = manager.prepare().unwrap();
    let old = manager.candidate().to_owned();
    fs::remove_file(first.path().join("gone")).unwrap();
    fs::write(second.path().join("new"), "next").unwrap();
    manager.merge(&first).unwrap();
    assert!(!old.exists());
    manager.merge(&second).unwrap();
    assert!(!manager.candidate().join("gone").exists());
    assert_eq!(fs::read(manager.candidate().join("new")).unwrap(), b"next");
    assert!(root.join("gone").exists());
    assert!(!root.join("new").exists());
}

#[test]
fn conflicting_file_and_directory_leave_the_previous_candidate_intact() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    git(root, &["init", "-q"]);
    git(
        root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "base",
            "--allow-empty",
        ],
    );
    for directory_first in [true, false] {
        let mut manager = WorktreeManager::open(root, &policy(root)).unwrap();
        let file = manager.prepare().unwrap();
        let directory = manager.prepare().unwrap();
        fs::write(file.path().join("component"), "file").unwrap();
        fs::create_dir(directory.path().join("component")).unwrap();
        fs::write(directory.path().join("component/item"), "nested").unwrap();
        let (first, second) = if directory_first {
            (&directory, &file)
        } else {
            (&file, &directory)
        };
        manager.merge(first).unwrap();
        let accepted = manager.candidate().to_owned();
        assert_eq!(manager.merge(second).unwrap_err().code, "merge_conflict");
        assert_eq!(manager.candidate(), accepted);
        let entry = if directory_first {
            "component/item"
        } else {
            "component"
        };
        assert_eq!(
            fs::read(accepted.join(entry)).unwrap(),
            fs::read(first.path().join(entry)).unwrap()
        );
        assert!(!root.join("component").exists());
    }
}
