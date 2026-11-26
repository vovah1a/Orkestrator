use orkestrator::application::scheduler::repository_keys;
use std::{fs, os::unix::fs::symlink, process::Command};

#[test]
fn aliases_and_linked_git_worktrees_share_reservations() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let alias = tmp.path().join("alias");
    let worktree = tmp.path().join("linked");
    fs::create_dir(&repo).unwrap();
    symlink(&repo, &alias).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        )
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "--allow-empty",
        "-qm",
        "initial",
    ]);
    git(&[
        "-c",
        "core.hooksPath=/dev/null",
        "worktree",
        "add",
        "--detach",
        worktree.to_str().unwrap(),
    ]);
    let keys = repository_keys(&repo).unwrap();
    assert_eq!(keys, repository_keys(&alias).unwrap());
    assert!(
        repository_keys(&worktree)
            .unwrap()
            .iter()
            .any(|k| keys.contains(k))
    );
    let unrelated = tmp.path().join("other");
    fs::create_dir(&unrelated).unwrap();
    assert!(
        repository_keys(&unrelated)
            .unwrap()
            .iter()
            .all(|k| !keys.contains(k))
    );
}

#[cfg(feature = "test-fixtures")]
mod execution {
    mod cancellation_latency;
    use orkestrator::{
        application::{
            Application,
            commands::{Command, CommandEnvelope},
        },
        domain::types::TaskConfig,
        execution::supervisor,
        storage::Store,
    };
    use rusqlite::{Connection, params};
    use serde_json::{Value, json};
    use std::{
        fs, thread,
        time::{Duration, Instant},
    };
    fn isolation_available() -> bool {
        let available = supervisor::available();
        assert!(
            available || std::env::var_os("ORKESTRATOR_REQUIRE_ISOLATION").is_none(),
            "bubblewrap isolation is required"
        );
        available
    }

    fn init_git_with_commit(root: &std::path::Path) {
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ],
        ] {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(root)
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }

    struct Workspace {
        app: Application,
        db: Connection,
        serial: std::cell::Cell<u32>,
        _root: tempfile::TempDir,
    }
    impl Workspace {
        fn new(slots: u32) -> Self {
            Self::with_supervisor(slots, env!("CARGO_BIN_EXE_orkestrator").into())
        }
        fn with_supervisor(slots: u32, supervisor: std::path::PathBuf) -> Self {
            let root = tempfile::tempdir().unwrap();
            let store = Store::open(&root.path().join("data")).unwrap();
            let path = root
                .path()
                .join("data/workspaces")
                .join(store.generation())
                .join("workspace.sqlite");
            let db = Connection::open(path).unwrap();
            db.pragma_update(None, "foreign_keys", true).unwrap();
            let c: Value =
                serde_json::from_str(include_str!("../../tests/fixtures/domain/catalog.json"))
                    .unwrap();
            let mut conn = c["connections"][0].clone();
            conn["command"] = json!("orkestrator-fixture");
            conn["network"] = json!("offline");
            db.execute(
                "INSERT INTO connections VALUES(?1,1,?2)",
                params![conn["id"].as_str(), conn.to_string()],
            )
            .unwrap();
            let mut global = c["global"].clone();
            global["parallelism"] = json!(slots);
            db.execute(
                "INSERT INTO workspace_settings VALUES('global',1,?1)",
                [global.to_string()],
            )
            .unwrap();
            let w = json!({"id":"w","name":"Test","defaults":{},"stages":[
                {"id":"draft","name":"Материал","type":"model","role":null,"successRoute":"next","errorRoute":"stop"},
                {"id":"accept","name":"Решение","type":"manual","approval":true,"successRoute":"finish","errorRoute":"draft"}
            ]});
            db.execute("INSERT INTO workflows VALUES('w',1,?1)", [w.to_string()])
                .unwrap();
            for id in ["a", "b", "alias"] {
                let mut project = c["projects"][0].clone();
                project["id"] = json!(id);
                let folder = root.path().join(id);
                if id == "alias" {
                    std::os::unix::fs::symlink(root.path().join("a"), &folder).unwrap();
                } else {
                    fs::create_dir(&folder).unwrap();
                }
                project["folder"] = json!(folder);
                db.execute(
                    "INSERT INTO projects VALUES(?1,1,?2)",
                    params![id, project.to_string()],
                )
                .unwrap();
            }
            let app = Application::with_fixture_binaries(
                store,
                supervisor,
                env!("CARGO_BIN_EXE_fixture_cli").into(),
            );
            Self {
                _root: root,
                app,
                db,
                serial: std::cell::Cell::new(0),
            }
        }
        fn send(&self, rev: i64, command: Command) -> Result<String, String> {
            let n = self.serial.get() + 1;
            self.serial.set(n);
            self.app
                .dispatch(CommandEnvelope {
                    generation: self.app.store.generation().into(),
                    request_id: n.to_string(),
                    expected_revision: rev,
                    command,
                })
                .map(|r| r.id)
                .map_err(|e| e.code)
        }
        fn task(&self, p: &str) -> String {
            let config: TaskConfig =
                serde_json::from_value(json!({"projectId":p,"workflowId":"w","modeId":"quality"}))
                    .unwrap();
            self.send(
                0,
                Command::CreateTask {
                    title: "fixture".into(),
                    description: "verify".into(),
                    config: Some(config),
                },
            )
            .unwrap()
        }
        fn rev(&self, id: &str) -> i64 {
            self.db
                .query_row("SELECT revision FROM tasks WHERE id=?1", [id], |r| r.get(0))
                .unwrap()
        }
        fn start(&self, id: &str) -> Result<String, String> {
            self.send(self.rev(id), Command::StartTask { task_id: id.into() })
        }
        fn state(&self, id: &str) -> String {
            self.db
                .query_row("SELECT status FROM tasks WHERE id=?1", [id], |r| r.get(0))
                .unwrap()
        }
        fn wait(&self, id: &str, status: &str) {
            let end = Instant::now() + Duration::from_secs(8);
            while self.state(id) != status {
                assert!(
                    Instant::now() < end,
                    "expected {status}, got {} ({})",
                    self.state(id),
                    self.db
                        .query_row("SELECT reason FROM schedule WHERE task_id=?1", [id], |r| {
                            r.get::<_, String>(0)
                        })
                        .unwrap()
                );
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    #[test]
    #[ignore = "Child process of crash_after_spawn"]
    fn crash_worker() {
        let data = std::env::var_os("ORKESTRATOR_TEST_DATA").unwrap();
        let task_id = std::env::var("ORKESTRATOR_TEST_TASK").unwrap();
        let app = Application::with_fixture_binaries(
            Store::open(std::path::Path::new(&data)).unwrap(),
            env!("CARGO_BIN_EXE_orkestrator").into(),
            env!("CARGO_BIN_EXE_fixture_cli").into(),
        );
        app.dispatch(CommandEnvelope {
            request_id: "crash-start".into(),
            generation: app.store.generation().into(),
            expected_revision: 1,
            command: Command::StartTask { task_id },
        })
        .unwrap();
        thread::sleep(Duration::from_secs(12));
    }

    #[test]
    fn parent_broker_runs_a_fresh_read_only_child_and_commits_its_result() {
        if !isolation_available() {
            return;
        }
        let w = Workspace::new(1);
        w.db.execute("UPDATE workspace_settings SET value=json_set(value,'$.maxSubagents',1) WHERE key='global'",[]).unwrap();
        w.db.execute(
            "UPDATE projects SET config=json_set(config,'$.policy.writeFiles',json('false'))",
            [],
        )
        .unwrap();
        let id = w.task("a");
        w.start(&id).unwrap();
        w.wait(&id, "awaiting_decision");
        let (parent_pid, child_pid, child_state, versions, budgets):(i64,i64,String,i64,i64)=w.db.query_row(
            "SELECT p.pid,c.pid,c.status,(SELECT count(*) FROM object_refs WHERE owner_id=c.id AND owner_type='delegate_result'),
             (SELECT count(*) FROM attempt_reservations WHERE task_id=r.task_id AND usage IS NOT NULL)
             FROM runs r JOIN attempts p ON p.run_id=r.id JOIN attempts c ON c.parent_id=p.id
             WHERE r.task_id=?1", [&id], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap();
        assert_ne!(parent_pid, child_pid);
        assert_eq!(
            (child_state.as_str(), versions, budgets),
            ("succeeded", 1, 2)
        );
    }

    #[test]
    fn stopping_parent_reaps_nested_supervisor_and_settles_both_reservations() {
        if !isolation_available() {
            return;
        }
        let w = Workspace::new(1);
        w.db.execute("UPDATE workspace_settings SET value=json_set(value,'$.maxSubagents',1) WHERE key='global'",[]).unwrap();
        w.db.execute(
            "UPDATE projects SET config=json_set(config,'$.policy.writeFiles',json('false'))",
            [],
        )
        .unwrap();
        fs::write(w._root.path().join("a/.fixture-child-wait"), "hold").unwrap();
        let task = w.task("a");
        w.start(&task).unwrap();
        let until = Instant::now() + Duration::from_secs(7);
        let (parent, child) = loop {
            if let Ok(pair)=w.db.query_row("SELECT p.pid,c.pid FROM attempts p JOIN attempts c ON c.parent_id=p.id WHERE c.status='running'",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))){break pair}
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(
            w.send(
                w.rev(&task),
                Command::ArchiveTask {
                    task_id: task.clone(),
                    archived: true
                }
            )
            .unwrap_err(),
            "archive_forbidden"
        );
        w.send(
            w.rev(&task),
            Command::StopTask {
                task_id: task.clone(),
            },
        )
        .unwrap();
        assert_eq!(w.state(&task), "stopped");
        for pid in [parent, child] {
            assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
        }
        let (pending,results):(i64,i64)=w.db.query_row("SELECT (SELECT count(*) FROM attempt_reservations WHERE usage IS NULL),(SELECT count(*) FROM object_refs WHERE owner_type='delegate_result')",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!((pending, results), (0, 0));
    }

    #[test]
    fn live_export_captures_running_attempt_and_committed_draft_then_import_interrupts_it() {
        use orkestrator::transfer::{
            export::{prepare_export, write_export},
            import::{ConfirmedReplacement, apply_import, prepare_import},
        };
        use std::sync::atomic::AtomicBool;
        if !isolation_available() {
            return;
        }
        let w = Workspace::new(1);
        fs::write(w._root.path().join("a/.fixture-wait"), "hold").unwrap();
        let task = w.task("a");
        w.start(&task).unwrap();
        let until = Instant::now() + Duration::from_secs(6);
        while !w
            .db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts WHERE status='running' AND pid IS NOT NULL)",
                [],
                |r| r.get::<_, bool>(0),
            )
            .unwrap()
        {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(25));
        }
        w.send(
            w.rev(&task),
            Command::SaveDraft {
                task_id: task.clone(),
                body: "draft at barrier".into(),
            },
        )
        .unwrap();
        let snapshot = prepare_export(&w.app.store).unwrap();
        w.send(
            w.rev(&task),
            Command::StopTask {
                task_id: task.clone(),
            },
        )
        .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("active.zip");
        let cancel = AtomicBool::new(false);
        write_export(&snapshot, &archive, &cancel, |_| {}).unwrap();
        drop(snapshot);
        drop(w);
        let dest = temp.path().join("second-device");
        let target = Store::open(&dest).unwrap();
        let preview = prepare_import(&target, &archive, &Default::default(), &cancel).unwrap();
        let confirmation = ConfirmedReplacement::confirm(preview.digest(), true).unwrap();
        apply_import(&target, preview, &Default::default(), confirmation, &cancel).unwrap();
        drop(target);
        let reopened = Store::open(&dest).unwrap();
        let db = Connection::open(
            dest.join("workspaces")
                .join(reopened.generation())
                .join("workspace.sqlite"),
        )
        .unwrap();
        let row:(String,String,String,i64,i64)=db.query_row("SELECT t.status,a.status,d.body,(SELECT count(*) FROM scheduler_queue),(SELECT count(*) FROM attempt_reservations WHERE usage IS NULL)
            FROM tasks t JOIN runs r ON r.task_id=t.id JOIN attempts a ON a.run_id=r.id JOIN drafts d ON d.task_id=t.id WHERE t.id=?1",
            [&task],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).unwrap();
        assert_eq!(
            row,
            (
                "interrupted".into(),
                "interrupted".into(),
                "draft at barrier".into(),
                0,
                0
            )
        );
    }

    #[test]
    fn technical_fallback_uses_new_process_same_inputs_and_one_budget() {
        if !isolation_available() {
            return;
        }
        let w = Workspace::new(1);
        let raw: String =
            w.db.query_row("SELECT config FROM connections", [], |r| r.get(0))
                .unwrap();
        let mut profile: Value = serde_json::from_str(&raw).unwrap();
        profile["id"] = "reserve".into();
        w.db.execute(
            "INSERT INTO connections VALUES('reserve',1,?1)",
            [profile.to_string()],
        )
        .unwrap();
        w.db.execute("UPDATE connections SET config=json_set(config,'$.cliAlias','simulate-unavailable') WHERE id='demo-astra'",[]).unwrap();
        let task = w.task("a");
        let config=serde_json::from_value(json!({"projectId":"a","workflowId":"w","modeId":"quality","overrides":{"fallbackConnectionIds":["reserve"],"maxAttempts":2}})).unwrap();
        w.send(
            w.rev(&task),
            Command::SetTaskConfig {
                task_id: task.clone(),
                config,
            },
        )
        .unwrap();
        w.start(&task).unwrap();
        w.wait(&task, "awaiting_decision");
        let result:(String,i64,i64,i64)=w.db.query_row("SELECT group_concat(a.status||':'||b.profile_index,',' ORDER BY ordinal),count(DISTINCT input_digest),count(DISTINCT supervisor_identity),count(DISTINCT instance_id) FROM attempts a JOIN attempt_reservations b ON a.id=b.attempt_id",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert_eq!(result, ("failed:0,succeeded:1".into(), 1, 2, 1));
        assert_eq!(
            w.db.query_row("SELECT count(*) FROM task_budgets", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );

        let project = w._root.path().join("b");
        let hold = project.join(".fixture-wait");
        fs::write(&hold, "hold primary").unwrap();
        let changed = w.task("b");
        let config = serde_json::from_value(json!({
            "projectId":"b", "workflowId":"w", "modeId":"quality",
            "overrides":{"fallbackConnectionIds":["reserve"],"maxAttempts":2}
        }))
        .unwrap();
        w.send(
            w.rev(&changed),
            Command::SetTaskConfig {
                task_id: changed.clone(),
                config,
            },
        )
        .unwrap();
        w.start(&changed).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let running: bool =
                w.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM attempts a JOIN runs r ON r.id=a.run_id
                    WHERE r.task_id=?1 AND a.status='running' AND a.pid IS NOT NULL)",
                    [&changed],
                    |r| r.get(0),
                )
                .unwrap();
            if running {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(25));
        }
        fs::write(project.join("user-file"), "keep this edit").unwrap();
        fs::remove_file(hold).unwrap();
        w.wait(&changed, "blocked");
        let (reason,count,pid):(String,u32,u32) = w.db.query_row(
            "SELECT s.reason,count(*),max(a.pid) FROM schedule s JOIN attempts a ON a.run_id=s.run_id WHERE s.task_id=?1",
            [&changed], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!((reason.as_str(), count), ("working_tree_changed", 1));
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
        assert_eq!(
            fs::read(project.join("user-file")).unwrap(),
            b"keep this edit"
        );
    }

    // The runner supplies synthetic credentials, a local Responses endpoint and the real supervisor.
    #[test]
    #[ignore = "run scripts/codex_offline.py"]
    fn codex_offline_resume_fallback_and_child_share_one_ledger() {
        let transport = std::path::PathBuf::from(
            std::env::var_os("ORK_TEST_TRANSPORT").expect("use the isolated test runner"),
        );
        assert_eq!(
            std::env::var_os("CODEX_HOME").unwrap(),
            transport.join("home").as_os_str()
        );
        let w = Workspace::with_supervisor(
            1,
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../scripts/codex_offline.py"),
        );
        fs::copy(
            transport.join("catalog.json"),
            w._root.path().join("a/catalog.json"),
        )
        .unwrap();
        let raw: String =
            w.db.query_row(
                "SELECT config FROM connections WHERE id='demo-astra'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut profile: Value = serde_json::from_str(&raw).unwrap();
        profile["network"] = json!("external");
        profile["command"] = json!("codex");
        for (id, model) in [
            ("demo-astra", "offline-primary"),
            ("rate", "offline-rate"),
            ("timeout", "offline-timeout"),
            ("backup", "offline-backup"),
        ] {
            profile["id"] = json!(id);
            profile["modelId"] = json!(model);
            w.db.execute("INSERT INTO connections VALUES(?1,1,?2) ON CONFLICT(id) DO UPDATE SET config=excluded.config",params![id,profile.to_string()]).unwrap();
        }
        w.db.execute("UPDATE projects SET config=json_set(config,'$.policy.writeFiles',json('false'),'$.policy.externalNetwork',json('true'))",[]).unwrap();
        let task = w.task("a");
        let config=serde_json::from_value(json!({"projectId":"a","workflowId":"w","modeId":"quality","overrides":{"maxSubagents":1,"maxAttempts":5,"timeoutMinutes":1,"unknownUsage":"continue","fallbackConnectionIds":["rate","timeout","backup"]}})).unwrap();
        w.send(
            w.rev(&task),
            Command::SetTaskConfig {
                task_id: task.clone(),
                config,
            },
        )
        .unwrap();
        w.start(&task).unwrap();
        w.wait(&task, "blocked");
        let reason = || {
            w.db.query_row(
                "SELECT reason FROM schedule WHERE task_id=?1",
                [&task],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
        };
        assert_eq!(reason(), "auth");
        assert_eq!(
            w.db.query_row("SELECT count(*) FROM attempts", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        w.send(
            w.rev(&task),
            Command::ResumeTask {
                task_id: task.clone(),
            },
        )
        .unwrap();
        let end = Instant::now() + Duration::from_secs(80);
        while w.state(&task) != "awaiting_decision" {
            assert!(
                w.state(&task) != "blocked" && Instant::now() < end,
                "{}",
                reason()
            );
            thread::sleep(Duration::from_millis(100));
        }
        let failures: String =
            w.db.query_row(
                "SELECT group_concat(json_extract(payload,'$.reason'),',' ORDER BY sequence)
             FROM execution_events WHERE kind='fallback'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(failures, "technical_unavailable,rate_limit,timeout");
        let counts: (u32, u32, u32, u32, u32) =
            w.db.query_row(
                "SELECT count(*),count(DISTINCT supervisor_identity),count(DISTINCT input_digest),
                    count(DISTINCT instance_id),max(ordinal) FROM attempts WHERE parent_id IS NULL",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(counts, (5, 5, 1, 1, 5));
        let (usage_rows, incomplete, known): (u32, u32, i64) = w.db.query_row(
            "SELECT count(*),sum(input_tokens IS NULL OR output_tokens IS NULL),
             sum(coalesce(CAST(input_tokens AS INTEGER),0)+coalesce(CAST(output_tokens AS INTEGER),0))
             FROM usage_records",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        let ledger: Value = serde_json::from_str(
            &w.db
                .query_row(
                    "SELECT ledger FROM task_budgets WHERE task_id=?1",
                    [&task],
                    |r| r.get::<_, String>(0),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!((usage_rows, incomplete), (6, 4));
        assert!(known > 0);
        fs::write(transport.join("known-tokens"), known.to_string()).unwrap();
        assert_eq!(ledger["known"], known.to_string());
        assert_eq!(ledger["incomplete"], true);
        assert_eq!(ledger["active"], json!({}));
        assert_eq!(w.db.query_row("SELECT count(*) FROM attempts c JOIN attempts p ON p.id=c.parent_id WHERE p.ordinal=5 AND p.status='succeeded' AND c.status='succeeded'",[],|r|r.get::<_,u32>(0)).unwrap(),1);
    }

    #[test]
    fn switching_profile_after_failure_cannot_reset_the_instance_limit() {
        use orkestrator::storage::{AttemptUpdate, Mutation, Query, QueryResult};
        let w = Workspace::new(1);
        let task = w.task("a");
        let mut profile: Value = serde_json::from_str(
            &w.db
                .query_row("SELECT config FROM connections", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap(),
        )
        .unwrap();
        profile["id"] = json!("backup");
        w.db.execute(
            "INSERT INTO connections VALUES('backup',1,?1)",
            [profile.to_string()],
        )
        .unwrap();
        let store = &w.app.store;
        let dispatch = |id: &str, command| {
            store
                .write(Mutation::Command(Box::new(CommandEnvelope {
                    generation: store.generation().into(),
                    request_id: id.into(),
                    expected_revision: w.rev(&task),
                    command,
                })))
                .unwrap()
        };
        dispatch(
            "reserve",
            Command::StartTask {
                task_id: task.clone(),
            },
        );
        let fail = || {
            let QueryResult::PreparedId(Some(id)) =
                store.read(Query::PreparedId(task.clone())).unwrap()
            else {
                panic!()
            };
            store
                .write(Mutation::Attempt {
                    task: task.clone(),
                    id,
                    update: AttemptUpdate::Failed {
                        code: "technical_unavailable".into(),
                    },
                })
                .unwrap();
        };
        fail();
        let config=serde_json::from_value(json!({"projectId":"a","workflowId":"w","modeId":"quality","overrides":{"connectionId":"backup","maxAttempts":2}})).unwrap();
        dispatch(
            "switch",
            Command::SetTaskConfig {
                task_id: task.clone(),
                config,
            },
        );
        dispatch(
            "second",
            Command::ResumeTask {
                task_id: task.clone(),
            },
        );
        fail();
        dispatch(
            "third",
            Command::ResumeTask {
                task_id: task.clone(),
            },
        );
        assert_eq!(w.state(&task), "blocked");
        assert_eq!(
            w.db.query_row("SELECT reason FROM schedule", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "attempt_limit"
        );
        let names:String=w.db.query_row("SELECT group_concat(ordinal||':'||json_extract(plan,'$.stages[0].connections[0].id'),',' ORDER BY ordinal) FROM attempts",[],|r|r.get(0)).unwrap();
        assert_eq!(names, "1:demo-astra,2:backup");
        assert_eq!(
            w.db.query_row(
                "SELECT count(DISTINCT instance_id) FROM attempts",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn reviewer_routes_each_failed_test_without_running_a_model() {
        use orkestrator::storage::{
            AttemptUpdate, DevelopmentResult, Mutation, Query, QueryResult,
        };
        for (cause, target) in [
            ("specification", "author"),
            ("implementation", "code"),
            ("test", "test"),
            ("environment", "review"),
        ] {
            let w = Workspace::new(1);
            let model = |id: &str, role: &str| json!({"id":id,"name":id,"type":"model","role":role,"successRoute":"next","errorRoute":"stop"});
            let flow = json!({"id":"w","name":"Classification","stages":[model("analysis","analyst"),model("test","tester"),model("review","specReviewer"),model("author","specAuthor"),model("code","smallExecutor"),
                {"id":"accept","name":"gate","type":"manual","approval":true,"successRoute":"finish","errorRoute":"stop"}]});
            w.db.execute(
                "UPDATE workflows SET config=?1 WHERE id='w'",
                [flow.to_string()],
            )
            .unwrap();
            let t = w.task("a");
            let store = &w.app.store;
            store
                .write(Mutation::Command(Box::new(CommandEnvelope {
                    generation: store.generation().into(),
                    expected_revision: 1,
                    request_id: "begin".into(),
                    command: Command::StartTask { task_id: t.clone() },
                })))
                .unwrap();
            let pending = || {
                let QueryResult::Pending(Some(p)) = store.read(Query::Pending(t.clone())).unwrap()
                else {
                    panic!()
                };
                p
            };
            let complete = |met, evidence: Value| {
                let p = pending();
                let update = |update| {
                    store
                        .write(Mutation::Attempt {
                            task: t.clone(),
                            id: p.id.clone(),
                            update,
                        })
                        .unwrap()
                };
                let artifact = store
                    .objects()
                    .put(&mut evidence.to_string().as_bytes())
                    .unwrap();
                update(AttemptUpdate::Input(
                    store.objects().put(&mut p.input.as_bytes()).unwrap(),
                ));
                update(AttemptUpdate::Spawned {
                    pid: 1,
                    identity: "unit-test".into(),
                });
                update(AttemptUpdate::Complete {
                    artifact,
                    criteria_met: met,
                    witness: None,
                    usage: None,
                    evidence: Box::new(
                        serde_json::from_value::<DevelopmentResult>(evidence).unwrap(),
                    ),
                });
            };
            complete(
                true,
                json!({"harness":{"rules":[{"source":"AGENTS.md","text":"Use Cargo"}],"checks":[{"source":"README.md","text":"cargo test"}]}}),
            );
            let input: Value = serde_json::from_str(&pending().input).unwrap();
            assert_eq!(
                input["harness"]["findings"]["checks"][0]["text"],
                "cargo test"
            );
            assert_eq!(input["requirements"][0]["text"], "verify");
            complete(false, json!({}));
            let diagnostic: Value = serde_json::from_str(&pending().input).unwrap();
            assert_eq!(diagnostic["stage"], "review");
            complete(
                true,
                json!({"diagnosis":{"failure":diagnostic["failedTest"],"cause":cause}}),
            );
            assert_eq!(
                w.db.query_row(
                    "SELECT stage_id FROM schedule WHERE task_id=?1",
                    [&t],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
                target
            );
            let (cycles, reason): (i64, String) =
                w.db.query_row(
                    "SELECT cycles,reason FROM schedule WHERE task_id=?1",
                    [&t],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            if cause == "environment" {
                assert_eq!((cycles, reason), (0, "environment_failure".into()));
            } else {
                assert_eq!(cycles, 1);
            }
        }
    }

    #[test]
    fn crash_after_spawn_preserves_disk_and_attempt_number() {
        if !isolation_available() {
            return;
        }
        let w = Workspace::new(1);
        let task = w.task("a");
        let Workspace { _root, db, app, .. } = w;
        drop(app);
        let data = _root.path().join("data");
        let file = _root.path().join("a/user-work");
        fs::write(&file, b"local changes").unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "execution::crash_worker"])
            .env("ORKESTRATOR_TEST_DATA", &data)
            .env("ORKESTRATOR_TEST_TASK", &task)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut spawned = false;
        while Instant::now() < deadline {
            spawned=db.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE status='running' AND pid IS NOT NULL AND supervisor_identity IS NOT NULL)",[],|r|r.get(0)).unwrap();
            if spawned {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(spawned);
        let app = Application::with_fixture_binaries(
            Store::open(&data).unwrap(),
            env!("CARGO_BIN_EXE_orkestrator").into(),
            env!("CARGO_BIN_EXE_fixture_cli").into(),
        );
        let workspace = Workspace {
            _root,
            db,
            app,
            serial: std::cell::Cell::new(100),
        };
        assert_eq!(workspace.state(&task), "interrupted");
        assert_eq!(fs::read(file).unwrap(), b"local changes");
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            match workspace.send(
                workspace.rev(&task),
                Command::ResumeTask {
                    task_id: task.clone(),
                },
            ) {
                Ok(_) => break,
                Err(e) if e == "supervisor_active" && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(25))
                }
                result => panic!("resume {result:?}"),
            }
        }
        workspace.wait(&task, "awaiting_decision");
        let attempts: String = workspace
            .db
            .query_row(
                "SELECT group_concat(ordinal||':'||status,',' ORDER BY ordinal) FROM attempts",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(attempts, "1:interrupted,2:succeeded");
    }

    #[test]
    fn resume_refuses_changed_attachment_before_reserving_new_attempt() {
        use orkestrator::storage::{Mutation, MutationResult};
        let w = Workspace::new(1);
        let t = w.task("a");
        let file = w.app.store.objects().put(&mut &b"input A"[..]).unwrap();
        let MutationResult::SelectedFile(handle) = w
            .app
            .store
            .write(Mutation::SelectFile(file.clone()))
            .unwrap()
        else {
            panic!()
        };
        w.send(
            w.rev(&t),
            Command::AttachFile {
                task_id: t.clone(),
                selected_file_handle: handle,
            },
        )
        .unwrap();
        w.start(&t).unwrap();
        if isolation_available() {
            w.wait(&t, "awaiting_decision");
        } else {
            w.wait(&t, "blocked");
        }
        w.send(w.rev(&t), Command::StopTask { task_id: t.clone() })
            .unwrap();
        let object = w
            ._root
            .path()
            .join("data/workspaces")
            .join(w.app.store.generation())
            .join("objects")
            .join(file.digest);
        fs::write(object, b"input B").unwrap();
        assert_eq!(
            w.send(w.rev(&t), Command::ResumeTask { task_id: t.clone() })
                .unwrap_err(),
            "corrupt_object"
        );
        assert_eq!(w.state(&t), "stopped");
        assert_eq!(
            w.db.query_row("SELECT count(*) FROM attempts", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    #[test]
    fn unpublished_result_never_advances_workflow() {
        let w = Workspace::new(1);
        let t = w.task("a");
        w.db.execute_batch("CREATE TRIGGER fail_result BEFORE INSERT ON stage_outputs BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap();
        w.start(&t).unwrap();
        w.wait(&t, "blocked");
        assert_eq!(
            w.db.query_row("SELECT count(*) FROM artifact_versions", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            w.db.query_row(
                "SELECT count(*) FROM attempts WHERE status='failed'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        if isolation_available() {
            assert_eq!(
                w.db.query_row("SELECT reason FROM schedule", [], |r| r.get::<_, String>(0))
                    .unwrap(),
                "constraint"
            );
        }
    }
    #[test]
    fn clarification_keeps_inflight_input_and_demands_a_new_result() {
        use std::io::Read;
        let w = Workspace::new(1);
        let t = w.task("a");
        w.start(&t).unwrap();
        if !isolation_available() {
            w.wait(&t, "blocked");
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        while !w.db.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE status='running' AND input_digest IS NOT NULL)",[],|r|r.get::<_,bool>(0)).unwrap(){
            assert!(Instant::now()<deadline);thread::sleep(Duration::from_millis(10));
        }
        w.send(
            w.rev(&t),
            Command::AppendMessage {
                task_id: t.clone(),
                body: "Additional criterion".into(),
            },
        )
        .unwrap();
        w.wait(&t, "blocked");
        w.send(w.rev(&t), Command::ResumeTask { task_id: t.clone() })
            .unwrap();
        w.wait(&t, "awaiting_decision");
        let inputs=w.db.prepare("SELECT input_digest,size_bytes FROM attempts JOIN objects ON objects.digest=attempts.input_digest ORDER BY ordinal").unwrap()
            .query_map([],|r|Ok(orkestrator::domain::types::ArtifactRef{digest:r.get(0)?,size_bytes:r.get::<_,i64>(1)? as u64})).unwrap().collect::<Result<Vec<_>,_>>().unwrap();
        let texts: Vec<String> = inputs
            .iter()
            .map(|r| {
                let mut text = String::new();
                w.app
                    .store
                    .objects()
                    .read(r)
                    .unwrap()
                    .read_to_string(&mut text)
                    .unwrap();
                text
            })
            .collect();
        assert_eq!(texts.len(), 2);
        assert!(!texts[0].contains("Additional criterion"));
        assert!(texts[1].contains("Additional criterion"));
    }
    #[test]
    fn development_uses_reviewed_spec_and_distinct_work_item_attempts() {
        let w = Workspace::new(1);
        let model = |id: &str, role: &str| json!({"id":id,"name":id,"type":"model","role":role,"successRoute":"next","errorRoute":"stop"});
        let flow = json!({"id":"w","name":"Development","stages":[model("requirements","specAuthor"),model("review","specReviewer"),
        {"id":"gate","name":"gate","type":"manual","approval":true,"successRoute":"next","errorRoute":"requirements"},
        model("split","decomposer"),model("build","smallExecutor")]});
        w.db.execute(
            "UPDATE workflows SET config=?1 WHERE id='w'",
            [flow.to_string()],
        )
        .unwrap();
        let t = w.task("a");
        w.start(&t).unwrap();
        if !isolation_available() {
            w.wait(&t, "blocked");
            return;
        }
        w.wait(&t, "awaiting_decision");
        let started = || {
            w.db.query_row(
                "SELECT count(*) FROM stage_instances WHERE stage_id='build'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(started(), 0);
        let(version_id,digest)=w.db.query_row("SELECT v.id,v.digest FROM artifact_versions v JOIN artifacts a ON a.id=v.artifact_id WHERE a.kind='requirements'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        w.send(
            w.rev(&t),
            Command::DecideArtifact {
                task_id: t.clone(),
                decision: orkestrator::domain::approvals::ArtifactDecision {
                    version_id,
                    digest,
                    kind: orkestrator::domain::approvals::DecisionKind::Approve,
                    comment: String::new(),
                },
            },
        )
        .unwrap();
        w.wait(&t, "blocked");
        assert_eq!(started(), 3);
        assert_eq!(w.db.query_row("SELECT count(*) FROM attempts a JOIN stage_instances s ON a.instance_id=s.id WHERE stage_id='build' AND a.ordinal=1 AND a.status='succeeded'",[],|r|r.get::<_,i64>(0)).unwrap(),3);
        assert_eq!(
            w.db.query_row("SELECT reason FROM schedule WHERE task_id=?1", [&t], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
            "verification_required"
        );
    }

    #[test]
    fn development_finishes_only_after_review_and_real_required_command() {
        if !isolation_available() {
            return;
        }
        for case in ["merged", "conflict", "source-edited", "missing", "changed"] {
            let w = Workspace::new(1);
            let delegated = matches!(case, "merged" | "conflict" | "source-edited");
            let model = |id: &str, role: &str| json!({"id":id,"name":id,"type":"model","role":role,"successRoute":"next","errorRoute":"stop"});
            let mut develop = model("develop", "smallExecutor");
            if delegated {
                develop["settings"] = json!({"maxSubagents":2});
            }
            let flow = json!({"id":"w","name":"Acceptance","stages":[model("analysis","analyst"),model("spec","specAuthor"),model("review","specReviewer"),
                {"id":"gate","name":"gate","type":"manual","approval":true,"successRoute":"next","errorRoute":"stop"},
                develop,model("inspect","codeReviewer"),model("verify","tester")]});
            w.db.execute(
                "UPDATE workflows SET config=?1 WHERE id='w'",
                [flow.to_string()],
            )
            .unwrap();
            let source = w._root.path().join("a");
            if delegated {
                init_git_with_commit(&source);
                fs::write(source.join("fixture-parallel-check"), "required").unwrap();
                if case == "conflict" {
                    fs::write(source.join("fixture-merge-conflict"), "on").unwrap();
                }
            } else {
                fs::write(
                    source.join("fixture-required-check"),
                    "acceptance.txt must contain data",
                )
                .unwrap();
                if case == "changed" {
                    fs::write(source.join("acceptance.txt"), "original content").unwrap();
                }
            }
            let t = w.task("a");
            w.start(&t).unwrap();
            w.wait(&t, "awaiting_decision");
            let (version_id,digest) = w.db.query_row("SELECT v.id,v.digest FROM specification_state s JOIN artifact_versions v ON v.id=s.version_id WHERE s.task_id=?1",[&t],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
            w.send(
                w.rev(&t),
                Command::DecideArtifact {
                    task_id: t.clone(),
                    decision: orkestrator::domain::approvals::ArtifactDecision {
                        version_id,
                        digest,
                        kind: orkestrator::domain::approvals::DecisionKind::Approve,
                        comment: String::new(),
                    },
                },
            )
            .unwrap();
            if matches!(case, "changed" | "source-edited") {
                let until = Instant::now() + Duration::from_secs(8);
                while !w.db.query_row("SELECT EXISTS(SELECT 1 FROM attempts a JOIN stage_instances i ON i.id=a.instance_id WHERE i.task_id=?1 AND stage_id='verify' AND a.status='running')",[&t],|r|r.get::<_,bool>(0)).unwrap(){
                    assert!(Instant::now()<until);thread::sleep(Duration::from_millis(10));
                }
                fs::write(source.join("acceptance.txt"), "other valid file").unwrap();
                w.wait(&t, "blocked");
                let reason: String =
                    w.db.query_row("SELECT reason FROM schedule WHERE task_id=?1", [&t], |r| {
                        r.get(0)
                    })
                    .unwrap();
                assert_eq!(
                    reason,
                    if delegated {
                        "working_tree_changed"
                    } else {
                        "code_changed"
                    }
                );
                assert_eq!(
                    fs::read(source.join("acceptance.txt")).unwrap(),
                    b"other valid file"
                );
                assert_eq!(
                    w.db.query_row(
                        "SELECT count(*) FROM code_acceptance WHERE test_id IS NOT NULL",
                        [],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                    0
                );
            } else if case == "merged" {
                w.wait(&t, "completed");
                for file in ["parent.txt", "write-a", "write-b"] {
                    assert!(!source.join(file).exists());
                }
                assert_eq!(w.db.query_row("SELECT count(*) FROM attempts WHERE parent_id IS NOT NULL AND status='succeeded'",[],|r|r.get::<_,i64>(0)).unwrap(),2);
                assert_eq!(
                    w.db.query_row(
                        "SELECT count(*) FROM object_refs WHERE owner_type='worktree_snapshot'",
                        [],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                    1
                );
                let receipt:String=w.db.query_row("SELECT check_results FROM code_acceptance WHERE review_id IS NOT NULL AND test_id IS NOT NULL",[],|r|r.get(0)).unwrap();
                let checks: Value = serde_json::from_str(&receipt).unwrap();
                assert_eq!(checks[0]["exitCode"], 0);
                assert_eq!(
                    checks[0]["argv"],
                    json!([
                        "/usr/bin/test",
                        "-s",
                        "parent.txt",
                        "-a",
                        "-s",
                        "write-a",
                        "-a",
                        "-s",
                        "write-b"
                    ])
                );
            } else if case == "conflict" {
                w.wait(&t, "blocked");
                assert_eq!(
                    w.db.query_row("SELECT reason FROM schedule WHERE task_id=?1", [&t], |r| {
                        r.get::<_, String>(0)
                    })
                    .unwrap(),
                    "merge_conflict"
                );
                assert_eq!(
                    w.db.query_row("SELECT count(*) FROM code_acceptance", [], |r| r
                        .get::<_, i64>(0))
                        .unwrap(),
                    0
                );
                assert!(!source.join("same.txt").exists());
            } else {
                let until = Instant::now() + Duration::from_secs(8);
                loop {
                    let failed:bool=w.db.query_row("SELECT EXISTS(SELECT 1 FROM test_diagnostics WHERE task_id=?1 UNION ALL SELECT 1 FROM attempts JOIN stage_instances i ON i.id=instance_id WHERE i.task_id=?1 AND stage_id='verify' AND status='failed')",[&t],|r|r.get(0)).unwrap();
                    if failed {
                        break;
                    }
                    assert!(
                        Instant::now() < until,
                        "failed required check was accepted: {}",
                        w.state(&t)
                    );
                    thread::sleep(Duration::from_millis(20));
                }
                assert_ne!(w.state(&t), "completed");
            }
        }
    }

    #[test]
    fn slot_and_repository_reservations_follow_execution_and_manual_wait() {
        let w = Workspace::new(1);
        let (a, b, alias) = (w.task("a"), w.task("b"), w.task("alias"));
        w.start(&a).unwrap();
        if !isolation_available() {
            w.wait(&a, "blocked");
            return;
        }
        w.start(&alias).unwrap();
        w.start(&b).unwrap();
        assert_eq!(w.state(&alias), "queued");
        assert_eq!(w.state(&b), "queued");
        w.wait(&a, "awaiting_decision");
        w.wait(&b, "awaiting_decision");
        assert_eq!(w.state(&alias), "queued");
        let (version,digest):(String,String)=w.db.query_row("SELECT v.id,v.digest FROM artifact_versions v JOIN artifacts a ON a.id=v.artifact_id WHERE a.task_id=?1",[&a],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        let decision = |digest| Command::DecideArtifact {
            task_id: a.clone(),
            decision: orkestrator::domain::approvals::ArtifactDecision {
                version_id: version.clone(),
                digest,
                kind: orkestrator::domain::approvals::DecisionKind::Approve,
                comment: String::new(),
            },
        };
        assert_eq!(
            w.send(w.rev(&a), decision("b".repeat(64))).unwrap_err(),
            "stale_version"
        );
        w.send(w.rev(&a), decision(digest)).unwrap();
        assert_eq!(w.state(&a), "completed");
        w.wait(&b, "awaiting_decision");
        w.wait(&alias, "awaiting_decision");
    }

    #[test]
    fn changing_active_project_permissions_requires_the_worker_to_stop() {
        use orkestrator::application::queries::{Query, QueryResult};
        use orkestrator::domain::catalog::{CatalogEdit, Entity};
        if !isolation_available() {
            return;
        }
        let w = Workspace::new(1);
        fs::write(w._root.path().join("a/.fixture-wait"), "wait").unwrap();
        let task = w.task("a");
        w.start(&task).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !w
            .db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts WHERE status='running')",
                [],
                |r| r.get::<_, bool>(0),
            )
            .unwrap()
        {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(10));
        }
        let project: String =
            w.db.query_row("SELECT config FROM projects WHERE id='a'", [], |r| r.get(0))
                .unwrap();
        let mut project: orkestrator::domain::types::Project =
            serde_json::from_str(&project).unwrap();
        project.policy.commands = false;
        let edit = || CatalogEdit::Update {
            id: "a".into(),
            entity: Entity::Project(project.clone()),
        };
        let QueryResult::CatalogImpact(ids) = w
            .app
            .query(Query::CatalogImpact {
                edit: Box::new(edit()),
                expected_revision: 1,
            })
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(ids.as_slice(), std::slice::from_ref(&task));
        assert_eq!(
            w.send(
                1,
                Command::SaveCatalogEntity {
                    edit: Box::new(edit())
                }
            )
            .unwrap_err(),
            "stop_before_edit"
        );
        w.send(
            w.rev(&task),
            Command::StopTask {
                task_id: task.clone(),
            },
        )
        .unwrap();
        w.send(
            1,
            Command::SaveCatalogEntity {
                edit: Box::new(edit()),
            },
        )
        .unwrap();
        assert!(
            w.send(
                w.rev(&task),
                Command::ResumeTask {
                    task_id: task.clone()
                }
            )
            .is_err()
        );
        assert_eq!(
            w.db.query_row("SELECT count(*) FROM attempts", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn closing_drains_waiting_and_active_work_but_preserves_unrequested_tasks() {
        let w = Workspace::new(1);
        let (a, b, c) = (w.task("a"), w.task("alias"), w.task("b"));
        w.start(&a).unwrap();
        if !isolation_available() {
            w.wait(&a, "blocked");
            return;
        }
        w.start(&b).unwrap();
        w.send(0, Command::PrepareClose).unwrap();
        assert_eq!(
            (w.state(&a), w.state(&b), w.state(&c)),
            ("stopped".into(), "stopped".into(), "queued".into())
        );
        assert_eq!(
            w.db.query_row("SELECT count(*) FROM attempts", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(w.start(&c).unwrap_err(), "closing");
        w.send(0, Command::CancelClose).unwrap();
        w.start(&c).unwrap();
        w.wait(&c, "awaiting_decision");
    }
    #[test]
    fn two_explicit_slots_allow_different_repos_and_resume_consumes_next_attempt() {
        let w = Workspace::new(2);
        let (a, b) = (w.task("a"), w.task("b"));
        w.start(&a).unwrap();
        w.start(&b).unwrap();
        if !isolation_available() {
            w.wait(&a, "blocked");
            w.wait(&b, "blocked");
            return;
        }
        let end = Instant::now() + Duration::from_secs(3);
        while w
            .db
            .query_row(
                "SELECT count(*) FROM attempts WHERE status='running'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            < 2
        {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(10));
        }
        w.send(w.rev(&a), Command::StopTask { task_id: a.clone() })
            .unwrap();
        assert_eq!(w.state(&a), "stopped");
        w.send(w.rev(&a), Command::ResumeTask { task_id: a.clone() })
            .unwrap();
        w.wait(&a, "awaiting_decision");
        w.wait(&b, "awaiting_decision");
        let ordinals:String=w.db.query_row("SELECT group_concat(ordinal,',' ORDER BY ordinal) FROM attempts WHERE instance_id IN (SELECT id FROM stage_instances WHERE task_id=?1)",[&a],|r|r.get(0)).unwrap();
        assert_eq!(ordinals, "1,2");
    }
}
