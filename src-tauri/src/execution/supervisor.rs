//! Private stdin is a length-prefixed request followed by a liveness pipe.
//! Only the supervisor writes status frames to stderr. Child stderr is drained.
use super::protocol::{GRACE_MS, SpawnSpec};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const MAX_REQUEST: usize = 2 * 1024 * 1024;
#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Notice {
    Started,
    Refused {
        code: String,
    },
    Exited {
        code: Option<i32>,
        stderr_bytes: u64,
        timed_out: bool,
    },
}
fn notice(n: Notice) -> io::Result<()> {
    let mut status = io::stderr().lock();
    serde_json::to_writer(&mut status, &n)?;
    status.write_all(b"\n")?;
    status.flush()
}

pub fn available() -> bool {
    probe(false)
}
fn probe(isolate_network: bool) -> bool {
    let mut cmd = Command::new("/usr/bin/bwrap");
    if isolate_network {
        cmd.args([
            "--unshare-net",
            "--unshare-ipc",
            "--unshare-uts",
            "--cap-drop",
            "ALL",
        ]);
    }
    cmd.args([
        "--unshare-pid",
        "--die-with-parent",
        "--ro-bind",
        "/usr",
        "/usr",
        "--symlink",
        "usr/lib",
        "/lib",
        "--symlink",
        "usr/lib64",
        "/lib64",
        "--proc",
        "/proc",
        "--",
        "/usr/bin/true",
    ])
    .env_clear()
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .status()
    .is_ok_and(|s| s.success())
}
struct PreparedCommand {
    command: Command,
    _pins: Vec<fs::File>,
    startup_lock: Option<tempfile::NamedTempFile>,
}

const STARTUP_LOCK: &str = "/run/ork-launch.lock";

impl PreparedCommand {
    fn revoke_startup(&self) -> io::Result<()> {
        // If flock already has its shared lock, it is in the signalled group and
        // will exec the CLI in place. Otherwise our exclusive lock prevents exec.
        if let Some(lock) = &self.startup_lock
            && let Err(fs::TryLockError::Error(e)) = lock.as_file().try_lock()
        {
            return Err(e);
        }
        Ok(())
    }

    fn terminate(&self, child: &mut Child) -> io::Result<std::process::ExitStatus> {
        let revoked = self.revoke_startup();
        let status = terminate(child, Duration::from_millis(GRACE_MS))?;
        revoked.map(|()| status)
    }
}

fn child_command(s: &SpawnSpec) -> io::Result<PreparedCommand> {
    let cwd = fs::canonicalize(&s.cwd)?;
    let exe = fs::canonicalize(&s.executable)?;
    if !s.cwd.is_absolute()
        || !s.executable.is_absolute()
        || !cwd.is_dir()
        || !exe.is_file()
        || s.timeout_ms == 0
    {
        return Err(io::Error::other("invalid request"));
    }
    if s.sandbox.is_some() && !s.full_containment {
        return Err(io::Error::other("namespace required"));
    }
    let pin = s
        .sandbox
        .as_ref()
        .map(|policy| policy.pin(&cwd))
        .transpose()?;
    let mut resources = Vec::new();
    let mut startup_lock = None;
    let kimi = s.sandbox.as_ref().is_some_and(|p| p.kimi_transport);
    let mut cmd = if s.full_containment {
        if !probe(s.sandbox.as_ref().is_some_and(|p| !p.network)) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "containment unavailable",
            ));
        }
        let mut b = Command::new("/usr/bin/bwrap");
        let guest = std::path::Path::new("/run/ork").join(
            s.executable
                .file_name()
                .ok_or_else(|| io::Error::other("executable"))?,
        );
        b.args([
            "--unshare-pid",
            "--die-with-parent",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
        ]);
        if let (Some(policy), Some(pin)) = (&s.sandbox, &pin) {
            b.args(["--unshare-ipc", "--unshare-uts", "--cap-drop", "ALL"]);
            if !policy.network {
                b.arg("--unshare-net");
            }
            if policy.codex_transport || kimi {
                let (binary, auth) = if kimi {
                    (
                        super::adapters::kimi::binary(),
                        super::adapters::kimi::auth_path(),
                    )
                } else {
                    (
                        super::adapters::codex::binary(),
                        super::sandbox::codex_auth_path(),
                    )
                };
                if !policy.network
                    || s.tool_baseline.is_some()
                    || binary.as_ref() != Some(&exe)
                    || (kimi && policy.codex_transport)
                {
                    return Err(io::Error::other("invalid CLI transport"));
                }
                let auth = auth.ok_or_else(|| io::Error::other("native auth unavailable"))?;
                if !auth.symlink_metadata().is_ok_and(|m| m.is_file()) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "native authentication unavailable",
                    ));
                }
                b.args([
                    "--dir",
                    "/run/ork/home",
                    "--setenv",
                    "HOME",
                    "/run/ork/home",
                ]);
                if kimi {
                    b.args([
                        "--dir",
                        "/run/ork/skills",
                        "--dir",
                        "/run/ork/work",
                        "--setenv",
                        "KIMI_CODE_HOME",
                        "/run/ork/home/.kimi-code",
                    ]);
                    for (guest, data) in [
                        (
                            "/run/ork/stage-agent.md",
                            include_bytes!("adapters/kimi-agent.md").as_slice(),
                        ),
                        (
                            "/run/ork/home/.kimi-code/config.toml",
                            include_bytes!("adapters/kimi-config.toml").as_slice(),
                        ),
                    ] {
                        let mut file = tempfile::tempfile()?;
                        file.write_all(data)?;
                        file.seek(SeekFrom::Start(0))?;
                        b.arg("--ro-bind-data")
                            .arg(file.as_raw_fd().to_string())
                            .arg(guest);
                        resources.push(file);
                    }
                    b.args([
                        "--perms",
                        "0700",
                        "--dir",
                        "/run/ork/home/.kimi-code/credentials",
                    ]);
                    b.arg("--ro-bind")
                        .arg(auth)
                        .arg("/run/ork/home/.kimi-code/credentials/kimi-code.json");
                } else {
                    b.args([
                        "--dir",
                        "/run/ork/home/.codex",
                        "--setenv",
                        "CODEX_HOME",
                        "/run/ork/home/.codex",
                    ]);
                    b.arg("--ro-bind")
                        .arg(auth)
                        .arg("/run/ork/home/.codex/auth.json");
                }
                if policy.codex_transport && policy.private_copy {
                    if policy.writable {
                        return Err(io::Error::other("invalid Codex workspace"));
                    }
                    let (name, contents): (&str, &[u8]) = if policy.edit_roots.is_some() {
                        (
                            "/run/ork/edits.schema.json",
                            include_bytes!("adapters/codex-edits.schema.json"),
                        )
                    } else {
                        (
                            "/run/ork/review.schema.json",
                            include_bytes!("adapters/codex-review.schema.json"),
                        )
                    };
                    let mut schema = tempfile::tempfile()?;
                    schema.write_all(contents)?;
                    schema.rewind()?;
                    b.arg("--ro-bind-data")
                        .arg(schema.as_raw_fd().to_string())
                        .arg(name);
                    resources.push(schema);
                }
                for name in super::sandbox::NETWORK_FILES {
                    b.args(["--ro-bind", name, name]);
                }
            }
            if policy.readable && !kimi {
                b.arg(if policy.writable {
                    "--bind-fd"
                } else {
                    "--ro-bind-fd"
                })
                .arg(pin.as_raw_fd().to_string())
                .arg(&cwd);
            } else if !kimi {
                b.arg("--dir").arg(&cwd);
            }
        } else {
            b.arg("--bind").arg(&cwd).arg(&cwd);
        }
        if let Some(socket) = &s.broker_socket {
            use std::os::unix::fs::FileTypeExt;
            if s.sandbox
                .as_ref()
                .is_none_or(|s| s.writable && !s.private_copy)
                || !socket.symlink_metadata()?.file_type().is_socket()
            {
                return Err(io::Error::other("invalid broker"));
            }
            if s.sandbox
                .as_ref()
                .is_some_and(|policy| policy.codex_transport)
            {
                let host = super::adapters::codex::code_mode_host()
                    .ok_or_else(|| io::Error::other("Codex Code Mode host unavailable"))?;
                b.arg("--ro-bind")
                    .arg(host)
                    .arg("/run/ork/codex-code-mode-host");
            }
            b.arg("--ro-bind").arg(socket).arg("/run/ork/broker.sock");
            b.arg("--ro-bind")
                .arg(std::env::current_exe()?)
                .arg("/run/ork/delegate-mcp");
        }
        let lock = tempfile::NamedTempFile::new()?;
        b.arg("--ro-bind-fd")
            .arg(lock.as_raw_fd().to_string())
            .arg(STARTUP_LOCK)
            .arg("--ro-bind")
            .arg(exe)
            .arg(&guest)
            .arg("--chdir")
            .arg(if kimi {
                std::path::Path::new("/run/ork/work")
            } else {
                &cwd
            })
            .arg("--")
            .args([
                "/usr/bin/flock",
                "--no-fork",
                "--shared",
                "--nonblock",
                "--",
                STARTUP_LOCK,
            ])
            .arg(&guest);
        startup_lock = Some(lock);
        b
    } else {
        Command::new(exe)
    };
    let mut input = tempfile::tempfile()?;
    input.write_all(s.input.as_bytes())?;
    input.seek(SeekFrom::Start(0))?;
    cmd.args(&s.args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .stdin(input)
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped());
    // Capture the expected parent before fork. No allocation in the forked child.
    if let Some(pin) = pin
        && !kimi
        && s.sandbox.as_ref().is_some_and(|p| p.readable)
    {
        resources.push(pin);
    }
    let inherited = resources
        .iter()
        .map(AsRawFd::as_raw_fd)
        .chain(startup_lock.iter().map(AsRawFd::as_raw_fd))
        .collect::<Vec<_>>();
    let expected = std::process::id() as libc::pid_t;
    unsafe {
        cmd.pre_exec(move || {
            // A private session keeps unrelated processes out of the job's group.
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            for fd in &inherited {
                if libc::fcntl(*fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != expected {
                libc::_exit(126)
            }
            Ok(())
        })
    };
    Ok(PreparedCommand {
        command: cmd,
        _pins: resources,
        startup_lock,
    })
}

fn cancelled(ms: i32) -> bool {
    let mut f = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // stdin after the request is exclusively the parent's liveness pipe.
    let rc = unsafe { libc::poll(&mut f, 1, ms) };
    rc > 0 || (rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted)
}
/// Observe a direct child without releasing its PID.
pub(super) fn exited_unreaped(pid: u32) -> io::Result<bool> {
    let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
    loop {
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT | libc::__WALL,
            )
        };
        if rc == 0 {
            return Ok(unsafe { info.si_pid() } != 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// A group pidfd addresses the original group even after its leader is reaped.
fn group_signal(fd: &OwnedFd, signal: libc::c_int) -> io::Result<bool> {
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            libc::PIDFD_SIGNAL_PROCESS_GROUP,
        )
    };
    if rc == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Ok(false);
    }
    Err(error)
}

/// Collect exits until no matching children remain (true) or one is still alive (false).
fn reap_children(selector: libc::pid_t, options: libc::c_int) -> io::Result<bool> {
    loop {
        match unsafe { libc::waitpid(selector, std::ptr::null_mut(), options) } {
            0 => return Ok(false),
            -1 => {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::ECHILD) => return Ok(true),
                    Some(libc::EINTR) => continue,
                    _ => return Err(error),
                }
            }
            _ => {}
        }
    }
}

fn signal_pinned(target: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    if unsafe { libc::kill(target, signal) } < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error);
        }
    }
    Ok(())
}

fn local_child_list() -> Option<fs::File> {
    // A procfs mounted in an ancestor PID namespace reports that namespace's
    // numbers. Only use its children file if signals use the same numbers.
    let status = fs::read_to_string("/proc/thread-self/status").ok()?;
    let ids = status
        .lines()
        .find_map(|line| line.strip_prefix("NSpid:"))?;
    if ids.split_ascii_whitespace().count() != 1 {
        return None;
    }
    fs::File::open("/proc/thread-self/children").ok()
}

fn kill_adopted(children: &mut fs::File) -> io::Result<()> {
    children.rewind()?;
    let mut pids = String::new();
    children.read_to_string(&mut pids)?;
    for word in pids.split_ascii_whitespace() {
        let pid: i32 = word.parse().map_err(io::Error::other)?;
        if pid <= 1 {
            return Err(io::Error::other("invalid child PID"));
        }
        // This dedicated subreaper is the only waiter. A confirmed direct child
        // cannot recycle its PID before we next collect an exit status.
        match exited_unreaped(pid as u32) {
            Ok(false) => signal_pinned(pid, libc::SIGKILL)?,
            Ok(true) => {}
            Err(e) if e.raw_os_error() == Some(libc::ECHILD) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn terminate_without_group_pidfd(
    child: &mut Child,
    grace: Duration,
) -> io::Result<std::process::ExitStatus> {
    let pgid = child.id() as libc::pid_t;
    signal_pinned(-pgid, libc::SIGTERM)?;
    let deadline = Instant::now() + grace;
    // Open before reaping the leader. Without procfs, keep its PGID pinned
    // through the entire grace period and use the original group escalation.
    let Some(mut children) = local_child_list() else {
        thread::sleep(deadline.saturating_duration_since(Instant::now()));
        signal_pinned(-pgid, libc::SIGKILL)?;
        let status = child.wait()?;
        reap_children(-pgid, 0)?;
        return Ok(status);
    };
    let tick = Duration::from_millis(2);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            signal_pinned(-pgid, libc::SIGKILL)?;
            break child.wait()?;
        }
        thread::sleep(tick.min(remaining));
    };
    // All orphans are adopted before the leader becomes waitable. This process
    // runs exactly one job. Only ECHILD proves that its whole tree is gone.
    while !reap_children(-1, libc::WNOHANG | libc::__WALL)? {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            // Newly orphaned grandchildren can appear after each pass.
            kill_adopted(&mut children)?;
            thread::sleep(tick);
        } else {
            thread::sleep(tick.min(remaining));
        }
    }
    Ok(status)
}

fn group_pidfd(pgid: libc::pid_t) -> Option<OwnedFd> {
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pgid, 0) };
    if raw < 0 {
        return None;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw as _) };
    matches!(group_signal(&fd, 0), Ok(true)).then_some(fd)
}

fn terminate(child: &mut Child, grace: Duration) -> io::Result<std::process::ExitStatus> {
    let pgid = child.id() as libc::pid_t;
    if let Some(fd) = group_pidfd(pgid) {
        group_signal(&fd, libc::SIGTERM)?;
        let deadline = Instant::now() + grace;
        loop {
            if let Some(status) = child.try_wait()? {
                reap_children(-pgid, libc::WNOHANG)?;
                if !group_signal(&fd, 0)? {
                    return Ok(status);
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(2)));
        }
        group_signal(&fd, libc::SIGKILL)?;
    } else {
        return terminate_without_group_pidfd(child, grace);
    }
    let status = child.wait()?;
    reap_children(-pgid, 0)?;
    Ok(status)
}

fn supervise() -> io::Result<()> {
    // A launcher may have ignored SIGCHLD. Keep waitable zombies until our
    // sole waiter collects them so that numeric signals retain their identity.
    if unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) } == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    let mut request = io::stdin().lock();
    let mut size = [0; 4];
    request.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    if size > MAX_REQUEST {
        return Err(io::Error::other("request too large"));
    }
    let mut bytes = vec![0; size];
    request.read_exact(&mut bytes)?;
    drop(request);
    let spec: SpawnSpec = serde_json::from_slice(&bytes)?;
    let _locks = super::locks::hold(&spec.repository_locks)?;
    let mut prepared = child_command(&spec)?;
    if cancelled(0) {
        return Ok(());
    }
    // Reparent orphaned descendants here before their leader can exit.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut child = prepared.command.spawn()?;
    let mut stderr = child.stderr.take().unwrap();
    let drain = thread::spawn(move || io::copy(&mut stderr, &mut io::sink()));
    if notice(Notice::Started).is_err() {
        prepared.terminate(&mut child)?;
        return Ok(());
    }
    let start = Instant::now();
    let (status, timed_out) = loop {
        if exited_unreaped(child.id())? {
            // A helper may still hold stdout or stderr open after its leader exits.
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let status = child.wait()?;
            reap_children(-(child.id() as libc::pid_t), 0)?;
            break (status, false);
        }
        let expired = start.elapsed() >= Duration::from_millis(spec.timeout_ms);
        if expired || cancelled(25) {
            break (prepared.terminate(&mut child)?, expired);
        }
    };
    let stderr_bytes = drain
        .join()
        .map_err(|_| io::Error::other("stderr reader"))??;
    notice(Notice::Exited {
        code: status.code(),
        stderr_bytes,
        timed_out,
    })
}
pub fn run() -> i32 {
    match supervise() {
        Ok(()) => 0,
        Err(e) => {
            let code = if e.kind() == io::ErrorKind::Unsupported {
                "containment_unavailable"
            } else if e.kind() == io::ErrorKind::PermissionDenied {
                "auth"
            } else {
                "spawn_failed"
            };
            let _ = notice(Notice::Refused { code: code.into() });
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escalation_skips_a_pid_that_is_not_a_direct_child() {
        use std::io::{BufRead, BufReader};
        let mut parent = Command::new("/bin/sh")
            .args(["-c", "exec 3<&0; cat <&3 >/dev/null & echo $!; wait $!"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pid = String::new();
        BufReader::new(parent.stdout.take().unwrap())
            .read_line(&mut pid)
            .unwrap();
        let mut candidates = tempfile::tempfile().unwrap();
        candidates.write_all(pid.as_bytes()).unwrap();
        kill_adopted(&mut candidates).unwrap();
        drop(parent.stdin.take());
        assert!(parent.wait().unwrap().success());
    }

    #[test]
    fn revoked_startup_cannot_execute_the_payload_or_cancel_another_attempt() {
        if !available() {
            assert!(std::env::var_os("ORKESTRATOR_REQUIRE_ISOLATION").is_none());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let spec = SpawnSpec {
            executable: "/usr/bin/touch".into(),
            args: vec!["marker".into()],
            cwd: dir.path().into(),
            input: String::new(),
            timeout_ms: 5000,
            sandbox: None,
            full_containment: true,
            repository_locks: vec![],
            broker_socket: None,
            tool_baseline: None,
        };
        let mut stopped = child_command(&spec).unwrap();
        let mut allowed = child_command(&spec).unwrap();
        stopped.revoke_startup().unwrap();

        // Model the inner process reaching exec after the group's TERM broadcast.
        let refused = stopped.command.output().unwrap();
        assert_eq!(refused.status.code(), Some(1));
        assert!(refused.stderr.is_empty());
        assert!(!dir.path().join("marker").exists());
        assert!(allowed.command.status().unwrap().success());
        assert!(dir.path().join("marker").exists());
    }

    #[test]
    fn cooperative_group_finishes_before_a_long_grace_deadline() {
        let mut child = Command::new("/usr/bin/sleep")
            .arg("20")
            .process_group(0)
            .spawn()
            .unwrap();
        if group_pidfd(child.id() as libc::pid_t).is_none() {
            child.kill().unwrap();
            child.wait().unwrap();
            return;
        }
        let start = Instant::now();
        let status = terminate(&mut child, Duration::from_secs(8)).unwrap();
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGTERM)
        );
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}
