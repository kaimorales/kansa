//! Bounded command execution for noninteractive CLI calls.
use anyhow::{bail, ensure, Context, Result};
use std::io::{self, Read, Seek, Write};
use std::process::{Child, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const STDERR_LIMIT: u64 = 32 * 1024;

#[derive(Debug)]
pub(crate) struct NotLaunched(anyhow::Error);
impl std::fmt::Display for NotLaunched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}
impl std::error::Error for NotLaunched {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

pub(crate) fn not_launched(err: impl Into<anyhow::Error>) -> anyhow::Error {
    anyhow::Error::new(NotLaunched(err.into()))
}

/// Preserve non-zero exit statuses for the caller to interpret. Never return
/// partial stdout as a complete response.
pub fn run(
    cmd: &mut Command,
    input: Option<&[u8]>,
    timeout: Duration,
    max_bytes: u64,
) -> Result<Output> {
    let (out, truncated) = capture(cmd, input, timeout, max_bytes)?;
    ensure!(
        !truncated,
        "{:?} stdout exceeds {max_bytes} bytes",
        cmd.get_program()
    );
    Ok(out)
}

/// For optional repository context only. A truncated response stops the
/// command early, so its exit status is meaningful only if truncated is false.
pub fn prefix(cmd: &mut Command, timeout: Duration, max_bytes: u64) -> Result<(Output, bool)> {
    capture(cmd, None, timeout, max_bytes)
}

enum Stream<T> {
    Stdout(T, bool),
    Stderr(Vec<u8>),
}

fn capture(
    cmd: &mut Command,
    input: Option<&[u8]>,
    timeout: Duration,
    max_bytes: u64,
) -> Result<(Output, bool)> {
    let (status, stdout, stderr, truncated) = capture_with(cmd, input, timeout, move |out| {
        let mut bytes = Vec::new();
        out.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        let truncated = bytes.len() as u64 > max_bytes;
        if truncated {
            bytes.pop();
        }
        Ok((bytes, truncated))
    })?;
    Ok((
        Output {
            status,
            stdout,
            stderr,
        },
        truncated,
    ))
}

/// Apply the same deadline and process-group cleanup to streaming readers.
/// A reader returning true deliberately stopped before EOF.
pub(crate) fn capture_with<T: Send + 'static>(
    cmd: &mut Command,
    input: Option<&[u8]>,
    timeout: Duration,
    read: impl FnOnce(ChildStdout) -> io::Result<(T, bool)> + Send + 'static,
) -> Result<(ExitStatus, T, Vec<u8>, bool)> {
    let started = Instant::now();
    let remaining = || timeout.saturating_sub(started.elapsed());
    let program = cmd.get_program().to_owned();
    let timed_out = || {
        anyhow::Error::from(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("{program:?} timed out after {timeout:?}"),
        ))
    };
    // Supply stdin without a writer that could block forever if the child
    // never reads. Prompt and review payloads may exceed a pipe buffer.
    let stdin = match input {
        Some(input) => {
            let mut f = tempfile::tempfile().map_err(not_launched)?;
            f.write_all(input).map_err(not_launched)?;
            f.rewind().map_err(not_launched)?;
            Stdio::from(f)
        }
        None => Stdio::null(),
    };
    cmd.stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    if remaining().is_zero() {
        return Err(not_launched(timed_out()));
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("Cannot start {:?}", cmd.get_program()))
        .map_err(not_launched)?;
    // Leave the process unreaped until both readers finish. An inherited
    // descriptor in a hung grandchild must not disable the deadline or let
    // the process-group ID be recycled before teardown.
    let result = (|| -> Result<_> {
        let out = child.stdout.take().context("missing stdout pipe")?;
        let err = child.stderr.take().context("missing stderr pipe")?;
        let (tx, rx) = mpsc::channel::<io::Result<Stream<T>>>();
        let stdout_tx = tx.clone();
        std::thread::Builder::new().spawn(move || {
            let _ = stdout_tx.send(read(out).map(|(value, short)| Stream::Stdout(value, short)));
        })?;
        std::thread::Builder::new().spawn(move || {
            let mut bytes = Vec::new();
            let mut reader = err.take(STDERR_LIMIT);
            let read = reader
                .read_to_end(&mut bytes)
                .and_then(|_| io::copy(&mut reader.into_inner(), &mut io::sink()));
            let _ = tx.send(read.map(|_| Stream::Stderr(bytes)));
        })?;

        let mut stdout = None;
        let mut stderr = Vec::new();
        for _ in 0..2 {
            match rx.recv_timeout(remaining()) {
                Ok(stream) => match stream? {
                    Stream::Stdout(value, true) => {
                        return Ok((terminate(&mut child)?, value, stderr, true));
                    }
                    Stream::Stdout(value, false) => stdout = Some(value),
                    Stream::Stderr(bytes) => stderr = bytes,
                },
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(timed_out()),
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("Command output reader stopped"),
            }
        }
        // Closing stdout/stderr does not imply the process has exited.
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok((status, stdout.context("missing stdout")?, stderr, false));
            }
            if remaining().is_zero() {
                return Err(timed_out());
            }
            std::thread::sleep(remaining().min(Duration::from_millis(10)));
        }
    })();
    if result.is_err() {
        let _ = terminate(&mut child);
    }
    result
}

fn terminate(child: &mut Child) -> io::Result<std::process::ExitStatus> {
    #[cfg(unix)]
    {
        // SAFETY: process_group(0) created a private group whose ID is
        // the unreaped child's positive PID. Never signal Kansa's group.
        unsafe {
            libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    child.wait()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_exit_status_and_rejects_partial_output() {
        // Cargo sets this path on all supported platforms.
        let mut cmd = Command::new(env!("CARGO"));
        cmd.arg("--version");
        let timeout = Duration::from_secs(5);
        let version = run(&mut cmd, None, timeout, 4096).unwrap();
        assert!(version.status.success());
        assert!(version.stdout.starts_with(b"cargo "));
        let limit = version.stdout.len() as u64;
        assert_eq!(
            run(&mut cmd, None, timeout, limit).unwrap().stdout,
            version.stdout
        );
        assert!(run(&mut cmd, None, timeout, limit - 1).is_err());
        let (out, truncated) = prefix(&mut cmd, timeout, 5).unwrap();
        assert!(truncated);
        assert_eq!(out.stdout, b"cargo");
    }

    #[test]
    #[cfg(unix)]
    fn drains_verbose_stderr_and_feeds_large_stdin() {
        let payload = vec![b'x'; 1024 * 1024];
        let out = run(
            Command::new("sh").args(["-c", "head -c 1048576 /dev/zero >&2; cat; exit 17"]),
            Some(&payload),
            Duration::from_secs(5),
            payload.len() as u64,
        )
        .unwrap();
        assert_eq!(out.stdout, payload);
        assert_eq!(out.status.code(), Some(17));
        assert_eq!(out.stderr.len() as u64, STDERR_LIMIT);
    }

    #[test]
    #[cfg(unix)]
    fn rejects_a_runaway_writer_before_the_timeout() {
        let err = run(
            Command::new("yes").arg("123"),
            None,
            Duration::from_secs(5),
            4096,
        )
        .unwrap_err();
        assert!(err.to_string().contains("exceeds 4096"));
    }

    #[test]
    #[cfg(unix)]
    fn deadline_survives_closed_pipes_and_unread_stdin() {
        let err = run(
            Command::new("sh").args(["-c", "exec >/dev/null 2>&1; sleep 20"]),
            Some(&vec![b'x'; 1024 * 1024]),
            Duration::from_millis(250),
            64,
        )
        .unwrap_err();
        assert!(err.to_string().contains("timed out"));
    }

    #[test]
    #[cfg(unix)]
    fn inherited_pipes_cannot_survive_group_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let err = run(
            Command::new("sh")
                .current_dir(dir.path())
                .args(["-c", "(sleep 1; touch leaked) & touch started; exit 0"]),
            None,
            Duration::from_millis(500),
            64,
        )
        .unwrap_err();
        assert!(err.to_string().contains("timed out"));
        assert!(dir.path().join("started").exists());
        std::thread::sleep(Duration::from_secs(1));
        assert!(!dir.path().join("leaked").exists());
    }
}
