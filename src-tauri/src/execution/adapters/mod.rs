use std::process::{Command, Stdio};
pub mod codex;
pub mod kimi;

pub fn next_fallback(
    code: &str,
    current: usize,
    count: usize,
    reaped: bool,
    unchanged: bool,
) -> Option<usize> {
    if !reaped || !unchanged || !matches!(code, "technical_unavailable" | "timeout" | "rate_limit")
    {
        return None;
    }
    current.checked_add(1).filter(|next| *next < count)
}

pub(super) fn basic_profile(p: &crate::domain::types::Connection, command: &str) -> bool {
    p.enabled
        && p.kind == "cli"
        && p.command.as_deref() == Some(command)
        && p.args.is_empty()
        && p.parameters.is_empty()
        && p.secret_ref.is_none()
        && p.env_refs.is_empty()
        && p.endpoint.is_none()
        && p.adapter.is_none()
        && [Some(p.model_id.as_str()), p.cli_alias.as_deref()]
            .into_iter()
            .flatten()
            .all(|v| {
                !v.is_empty()
                    && v.len() <= 128
                    && !v.starts_with('-')
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._/".contains(&b))
            })
}
pub(super) fn verified_version(exe: &std::path::Path, expected: &str) -> bool {
    let Ok(home) = tempfile::tempdir() else {
        return false;
    };
    use std::{
        io::Read,
        os::fd::AsRawFd,
        os::unix::process::CommandExt,
        time::{Duration, Instant},
    };
    let Ok(mut child) = Command::new(exe)
        .arg("--version")
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", "/usr/bin:/bin")
        .current_dir(home.path())
        .process_group(0)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
    else {
        return false;
    };
    let mut output = child.stdout.take().expect("piped stdout");
    let fd = output.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut bytes = Vec::new();
    let mut buf = [0; 256];
    let complete = flags >= 0
        && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0
        && loop {
            if Instant::now() >= deadline {
                break false;
            }
            match output.read(&mut buf) {
                Ok(0) => match super::supervisor::exited_unreaped(child.id()) {
                    Ok(true) => break true,
                    Ok(false) => {}
                    Err(_) => break false,
                },
                Ok(n) => {
                    if bytes.len() + n > 256 {
                        break false;
                    }
                    bytes.extend_from_slice(&buf[..n]);
                    continue;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => break false,
            }
            std::thread::sleep(Duration::from_millis(15));
        };
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    child.wait().is_ok_and(|status| status.success())
        && complete
        && bytes.strip_suffix(b"\n") == Some(expected.as_bytes())
}
#[cfg(test)]
mod tests {
    use super::verified_version;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn version_probe_requires_exact_bounded_output() {
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("cli");
        std::fs::write(&exe, "#!/bin/sh\nprintf 'demo 1\\n'\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(verified_version(&exe, "demo 1"));
        std::fs::write(&exe, "#!/bin/sh\nexec /usr/bin/yes unexpected\n").unwrap();
        assert!(!verified_version(&exe, "demo 1"));
    }
}
