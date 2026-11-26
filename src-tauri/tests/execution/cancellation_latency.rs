use super::{
    Command, Duration, Instant, Workspace, fs, init_git_with_commit, json, params, supervisor,
    thread,
};
use orkestrator::domain::approvals::{ArtifactDecision, DecisionKind};
use rusqlite::OptionalExtension;
use std::{os::fd::AsRawFd, path::Path};

fn populate(root: &Path) {
    fs::File::create(root.join("000-large.bin"))
        .unwrap()
        .set_len(128 * 1024 * 1024)
        .unwrap();
    let payload = [0x55; 4096];
    for group in 0..32 {
        let folder = root.join(format!("files-{group:02}"));
        fs::create_dir(&folder).unwrap();
        for i in 0..64 {
            fs::write(folder.join(i.to_string()), payload).unwrap();
        }
    }
}

fn wait_for_read(path: &Path) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .any(|e| fs::read_link(e.path()).is_ok_and(|target| target == path))
        {
            return;
        }
        assert!(
            Instant::now() < end,
            "worker never opened {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn approve_spec(w: &Workspace, task: &str) {
    w.wait(task, "awaiting_decision");
    let (version_id, digest) =
        w.db.query_row(
            "SELECT v.id, v.digest FROM specification_state s
         JOIN artifact_versions v ON v.id = s.version_id WHERE s.task_id = ?1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    w.send(
        w.rev(task),
        Command::DecideArtifact {
            task_id: task.into(),
            decision: ArtifactDecision {
                version_id,
                digest,
                kind: DecisionKind::Approve,
                comment: String::new(),
            },
        },
    )
    .unwrap();
}

fn wait_for_pid(w: &Workspace, task: &str) -> i64 {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let pid =
            w.db.query_row(
                "SELECT a.pid FROM attempts a JOIN stage_instances i ON i.id = a.instance_id
             WHERE i.task_id = ?1 AND a.status = 'running'",
                [task],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert!(Instant::now() < end, "fixture never started");
        if let Some(pid) = pid {
            return pid;
        }
        thread::sleep(Duration::from_micros(250));
    }
}

fn fixture_ready(marker: &fs::File) -> bool {
    match marker.try_lock() {
        Err(fs::TryLockError::WouldBlock) => true,
        Err(fs::TryLockError::Error(e)) => panic!("fixture marker: {e}"),
        Ok(()) => {
            marker.unlock().unwrap();
            false
        }
    }
}

fn wait_for_fixture(root: &Path) {
    let marker = fs::File::open(root.join(".fixture-wait")).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while !fixture_ready(&marker) {
        assert!(Instant::now() < end, "fixture did not reach its wait loop");
        thread::sleep(Duration::from_millis(1));
    }
}

// Freeze only this fixture's bubblewrap monitor so SIGTERM stays pending.
// The supervisor and the dispatching application continue to run normally.
fn suspend_fixture_monitor(supervisor: i64) -> i32 {
    let children =
        fs::read_to_string(format!("/proc/{supervisor}/task/{supervisor}/children")).unwrap();
    let pid: i32 = children
        .trim()
        .parse()
        .expect("expected one bubblewrap child");
    let dir = fs::File::open(format!("/proc/{pid}")).unwrap();
    let pinned = format!("/proc/self/fd/{}", dir.as_raw_fd());
    assert_eq!(
        fs::read_link(format!("{pinned}/exe")).unwrap(),
        Path::new("/usr/bin/bwrap")
    );
    assert_eq!(unsafe { libc::getpgid(pid) }, pid);
    assert_eq!(
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                dir.as_raw_fd(),
                libc::SIGSTOP,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        },
        0
    );
    let end = Instant::now() + Duration::from_secs(2);
    while !fs::read_to_string(format!("{pinned}/status"))
        .unwrap()
        .lines()
        .any(|line| line.starts_with("State:\tT"))
    {
        assert!(Instant::now() < end, "fixture monitor did not stop");
        thread::sleep(Duration::from_millis(1));
    }
    pid
}

#[test]
#[ignore = "manual Linux StopTask latency measurement on a 136 MiB tree"]
fn measure_stop_latency() {
    measure_phases(&[
        "fallback",
        "worktree",
        "starting",
        "starting-stalled",
        "running",
        "running-stalled",
    ]);
}

#[test]
#[ignore = "boots in the Linux 6.1 CI guest"]
fn linux61_bubblewrap_cancellation() {
    let release = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap();
    let seccomp = unsafe { libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) };
    println!("kernel={} seccomp={seccomp}", release.trim());
    assert!(release.starts_with("6.1."));
    assert_eq!(seccomp, 0);
    assert_eq!(unsafe { libc::geteuid() }, 1000);
    let process = fs::File::open("/proc/self").unwrap();
    let probe = |flags: libc::c_uint| unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            process.as_raw_fd(),
            0,
            std::ptr::null::<libc::siginfo_t>(),
            flags,
        )
    };
    assert_eq!(probe(0), 0);
    let group = probe(libc::PIDFD_SIGNAL_PROCESS_GROUP);
    let errno = std::io::Error::last_os_error().raw_os_error();
    assert_eq!((group, errno), (-1, Some(libc::EINVAL)));
    measure_phases(&["starting", "starting-stalled", "running", "running-stalled"]);
}

fn measure_phases(phases: &[&str]) {
    assert!(supervisor::available(), "working bubblewrap required");
    for &phase in phases {
        let supervisor = std::env::var_os("ORKESTRATOR_BENCH_SUPERVISOR")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_orkestrator").into());
        let w = Workspace::with_supervisor(1, Path::new(&supervisor).canonicalize().unwrap());
        let root = w._root.path().join("a");
        populate(&root);
        match phase {
            "fallback" => {
                w.db.execute("INSERT INTO connections SELECT 'reserve',1,json_set(config,'$.id','reserve') FROM connections WHERE id='demo-astra'", []).unwrap();
                w.db.execute("UPDATE workspace_settings SET value=json_set(value,'$.fallbackConnectionIds',json('[\"reserve\"]'),'$.maxAttempts',2) WHERE key='global'", []).unwrap();
            }
            "worktree" => {
                init_git_with_commit(&root);
                let model = |id: &str, role: &str| json!({"id":id,"name":id,"type":"model","role":role,"successRoute":"next","errorRoute":"stop"});
                let mut dev = model("develop", "smallExecutor");
                dev["settings"] = json!({"maxSubagents": 2});
                let flow = json!({"id":"w","name":"Benchmark","stages":[model("analysis","analyst"),model("spec","specAuthor"),model("review","specReviewer"),
                    {"id":"gate","name":"gate","type":"manual","approval":true,"successRoute":"next","errorRoute":"stop"},dev]});
                w.db.execute(
                    "UPDATE workflows SET config=?1 WHERE id='w'",
                    [flow.to_string()],
                )
                .unwrap();
            }
            _ => fs::write(root.join(".fixture-wait"), "hold").unwrap(),
        }
        let during_startup = matches!(phase, "starting" | "starting-stalled");
        let stalled = matches!(phase, "starting-stalled" | "running-stalled");
        let mut samples = 0;
        let mut before_deadline = 0;
        for _ in 0..25 {
            if samples == 5 {
                break;
            }
            let task = w.task("a");
            w.start(&task).unwrap();
            if phase == "worktree" {
                approve_spec(&w, &task);
            }
            let stage = if phase == "worktree" {
                "develop"
            } else {
                "draft"
            };
            let mut frozen = None;
            let pid = if during_startup || matches!(phase, "running" | "running-stalled") {
                let pid = wait_for_pid(&w, &task);
                if !during_startup {
                    wait_for_fixture(&root);
                }
                if stalled {
                    frozen = Some((pid, suspend_fixture_monitor(pid)));
                }
                Some(pid)
            } else {
                wait_for_read(&root.join("000-large.bin"));
                None
            };
            let rev = w.rev(&task);
            let missed_startup = during_startup
                && fixture_ready(&fs::File::open(root.join(".fixture-wait")).unwrap());
            let start = Instant::now();
            w.send(
                rev,
                Command::StopTask {
                    task_id: task.clone(),
                },
            )
            .unwrap();
            let elapsed = start.elapsed();
            if let Some((supervisor, monitor)) = frozen {
                println!("stop_monitor phase={phase} supervisor={supervisor} monitor={monitor}");
            }
            if stalled {
                assert!(
                    elapsed >= Duration::from_millis(orkestrator::execution::protocol::GRACE_MS)
                );
            }
            assert_eq!(w.state(&task), "stopped");
            let result: (i64, i64, i64, i64) =
                w.db.query_row(
                    "SELECT count(*), count(a.pid), sum(b.usage IS NULL), count(o.version_id)
                 FROM attempts a JOIN stage_instances i ON i.id = a.instance_id
                 JOIN attempt_reservations b ON b.attempt_id = a.id
                 LEFT JOIN stage_outputs o ON o.attempt_id = a.id
                 WHERE i.task_id = ?1 AND i.stage_id = ?2",
                    params![task, stage],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .unwrap();
            assert_eq!(result, (1, i64::from(pid.is_some()), 0, 0));
            if let Some(pid) = pid {
                assert!(!Path::new(&format!("/proc/{pid}")).exists());
            }
            if missed_startup {
                continue;
            }
            samples += 1;
            if elapsed < Duration::from_millis(orkestrator::execution::protocol::GRACE_MS) {
                before_deadline += 1;
            }
            println!(
                "stop_latency phase={phase} trial={samples} ms={:.2}",
                elapsed.as_secs_f64() * 1000.0
            );
        }
        assert_eq!(samples, 5, "could not observe the {phase} phase five times");
        // Historical binaries can be supplied to measure the slower baseline.
        if matches!(phase, "starting" | "running")
            && std::env::var_os("ORKESTRATOR_BENCH_SUPERVISOR").is_none()
        {
            assert!(
                before_deadline >= 3,
                "{phase} median reached the SIGKILL deadline"
            );
        }
    }
}
