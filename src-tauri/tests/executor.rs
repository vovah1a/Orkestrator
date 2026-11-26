#![cfg(feature = "test-fixtures")]
use orkestrator::execution::{executor::Executor, protocol::*};
fn executor() -> Executor {
    Executor {
        supervisor: env!("CARGO_BIN_EXE_orkestrator").into(),
    }
}
fn fixture(case: &str) -> SpawnSpec {
    SpawnSpec {
        executable: env!("CARGO_BIN_EXE_fixture_cli").into(),
        cwd: std::env::temp_dir(),
        args: vec![case.into()],
        input: "hello".into(),
        timeout_ms: 5000,
        sandbox: None,
        full_containment: false,
        repository_locks: Vec::new(),
        broker_socket: None,
        tool_baseline: None,
    }
}
#[tokio::test]
async fn fragmented_output_is_bounded_and_stderr_is_not_exposed() {
    let mut handle = executor().start(fixture("fragmented")).await.unwrap();
    let Some(ExecutionEvent::Output { text }) = handle.next().await else {
        panic!("missing output")
    };
    assert_eq!(text, "hello");
    let report = handle.wait().await.unwrap();
    assert_eq!(report.transcript.result, Some(true));
    assert!(report.transcript.stderr_bytes > 0);
    assert!(!format!("{report:?}").contains("private-sentinel"));
}
#[tokio::test]
async fn exit_zero_alone_is_not_a_stage_result() {
    let handle = executor().start(fixture("empty")).await.unwrap();
    assert_eq!(handle.wait().await.unwrap_err().code, "missing_result");
}
#[tokio::test]
async fn oversized_frame_closes_and_reaps_the_process() {
    let handle = executor().start(fixture("large")).await.unwrap();
    assert_eq!(handle.wait().await.unwrap_err().code, "frame_limit");
}
#[tokio::test]
async fn cancel_returns_after_teardown() {
    let handle = executor().start(fixture("hold")).await.unwrap();
    let report = handle.cancel().await.unwrap();
    assert!(report.cancelled);
}

#[tokio::test]
async fn mandatory_containment_reaps_detached_descendant_or_refuses_before_spawn() {
    let root = tempfile::tempdir().unwrap();
    let mut spec = fixture("tree");
    spec.cwd = root.path().into();
    spec.full_containment = true;
    let mut handle = match executor().start(spec).await {
        Ok(h) => h,
        Err(e) => {
            assert!(
                std::env::var_os("ORKESTRATOR_REQUIRE_ISOLATION").is_none(),
                "required isolation: {}",
                e.code
            );
            assert_eq!(e.code, "containment_unavailable");
            assert!(!root.path().join("locked").exists());
            return;
        }
    };
    assert!(matches!(
        handle.next().await,
        Some(ExecutionEvent::Output { .. })
    ));
    for _ in 0..150 {
        if root.path().join("locked").exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let owned = std::fs::File::open(root.path().join("owned.lock")).unwrap();
    assert!(owned.try_lock().is_err());
    assert!(handle.cancel().await.unwrap().cancelled);
    owned.try_lock().unwrap();
}

#[test]
fn closed_parent_pipe_between_prepare_and_spawn_prevents_execution() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let root = tempfile::tempdir().unwrap();
    let mut spec = fixture("mark");
    spec.cwd = root.path().into();
    let data = serde_json::to_vec(&spec).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_orkestrator"))
        .arg("--supervise")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    pipe.write_all(&(data.len() as u32).to_be_bytes()).unwrap();
    pipe.write_all(&data).unwrap();
    drop(pipe);
    child.wait().unwrap();
    assert!(!root.path().join("spawned").exists());
}

#[tokio::test]
async fn background_helper_cannot_hold_output_open_after_its_leader_exits() {
    let mut spec = fixture("empty");
    spec.executable = "/bin/sh".into();
    spec.args = vec![
        "-c".into(),
        r#"sleep 8 & echo '{"type":"finished","ok":true}'"#.into(),
    ];
    let report = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        executor().start(spec).await.unwrap().wait().await.unwrap()
    })
    .await
    .expect("orphaned helper kept the supervisor waiting");
    assert_eq!(report.exit_code, Some(0));
    assert_eq!(report.transcript.result, Some(true));
}

#[tokio::test]
async fn cancel_waits_for_helpers_after_the_group_leader_exits() {
    use std::time::{Duration, Instant};

    for stubborn in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut spec = fixture("hold");
        spec.cwd = root.path().into();
        spec.executable = "/bin/sh".into();
        // The leader exits on TERM. Its helper either finishes a cleanup handler
        // or ignores TERM and holds no pipe that could keep the supervisor waiting.
        let helper = if stubborn {
            r#"trap '' TERM
               sleep 8 >/dev/null 2>&1 &
               echo $! > grandchild.pid
               echo $$ > helper.pid
               echo '{"type":"output","text":"ready"}'
               exec >/dev/null 2>&1
               wait"#
        } else {
            r#"mkfifo waiting
               exec 3<>waiting
               trap 'sleep 0.06; touch cleaned; exit 0' TERM
               echo $$ > helper.pid
               echo '{"type":"output","text":"ready"}'
               read -r unused <&3"#
        };
        spec.args = vec![
            "-c".into(),
            r#"sh -c "$1" & wait"#.into(),
            "leader".into(),
            helper.into(),
        ];
        let mut handle = executor().start(spec).await.unwrap();
        assert!(matches!(
            handle.next().await,
            Some(ExecutionEvent::Output { .. })
        ));
        let pid = std::fs::read_to_string(root.path().join("helper.pid")).unwrap();
        let start = Instant::now();
        let report = tokio::time::timeout(Duration::from_secs(4), handle.cancel())
            .await
            .expect("group teardown timed out")
            .unwrap();
        assert!(report.cancelled);
        assert!(!std::path::Path::new(&format!("/proc/{}", pid.trim())).exists());
        if stubborn {
            assert!(start.elapsed() >= Duration::from_millis(GRACE_MS));
            let pid = std::fs::read_to_string(root.path().join("grandchild.pid")).unwrap();
            assert!(!std::path::Path::new(&format!("/proc/{}", pid.trim())).exists());
        } else {
            assert!(root.path().join("cleaned").exists());
        }
    }
}
