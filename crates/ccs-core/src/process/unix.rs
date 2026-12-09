use std::io::{self, Read};
use std::os::fd::AsFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
use rustix::time::Timespec;

use super::{
    CapturedOutput, DRAIN_DEADLINE, Drain, PipeStep, PollRead, ProcessError, ProcessExit,
    ProcessSpec,
};
use crate::run::CancellationToken;

const GRACE_INTERVAL: Duration = Duration::from_millis(150);

enum WaitOutcome {
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    TimedOut,
    Cancelled,
}

/// A child pipe that is polled with a bounded wait before every read.
struct Pipe<T>(T);

impl<T: Read + AsFd + Send + 'static> PollRead for Pipe<T> {
    fn poll_read(&mut self, buf: &mut [u8], wait: Duration) -> io::Result<PipeStep> {
        let timeout = Timespec {
            tv_sec: wait.as_secs() as _,
            tv_nsec: wait.subsec_nanos() as _,
        };
        let mut fds = [PollFd::new(&self.0, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) | Err(Errno::INTR) => return Ok(PipeStep::Idle),
            Ok(_) => {}
            Err(error) => return Err(error.into()),
        }
        match self.0.read(buf) {
            Ok(0) => Ok(PipeStep::Eof),
            Ok(n) => Ok(PipeStep::Data(n)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(PipeStep::Idle),
            Err(error) => Err(error),
        }
    }
}

/// Stops the whole group after a timeout or cancellation: SIGTERM while the
/// leader is un-reaped (so the PGID cannot be reused), a short grace window,
/// SIGKILL, then reap the leader.
fn kill_group(child: &mut Child, pgid: Pid) {
    let _ = kill_process_group(pgid, Signal::TERM);
    std::thread::sleep(GRACE_INTERVAL);
    let _ = kill_process_group(pgid, Signal::KILL);
    let _ = child.wait();
}

/// Reports whether the leader has exited, without reaping it. Leaving it
/// un-reaped keeps its PID, and therefore the group ID, from being reused
/// while the rest of the group is killed.
fn leader_exited(pid: Pid) -> io::Result<bool> {
    match waitid(
        WaitId::Pid(pid),
        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
    ) {
        Ok(status) => Ok(status.is_some()),
        Err(Errno::INTR) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn run(
    spec: &ProcessSpec,
    workdir: &Path,
    cancel: &CancellationToken,
) -> Result<ProcessExit, ProcessError> {
    if cancel.is_cancelled() {
        return Ok(ProcessExit::Cancelled);
    }

    let mut cmd = Command::new(&spec.executable);
    cmd.args(&spec.args);
    cmd.current_dir(workdir);
    cmd.env_clear();
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.process_group(0);
    #[cfg(target_os = "linux")]
    {
        // SAFETY: The closure runs in the forked child before `exec` and
        // makes one prctl system call, which is async-signal-safe and does
        // not allocate or take a lock.
        unsafe {
            cmd.pre_exec(|| rustix::thread::set_no_new_privs(true).map_err(io::Error::from));
        }
    }

    let mut child = cmd.spawn().map_err(ProcessError::Spawn)?;
    let raw_pid = i32::try_from(child.id())
        .map_err(|_| ProcessError::Supervision(io::Error::other("process id overflow")))?;
    let pgid = Pid::from_raw(raw_pid)
        .ok_or_else(|| ProcessError::Supervision(io::Error::other("unexpected zero process id")))?;

    let (Some(stdout_pipe), Some(stderr_pipe)) = (child.stdout.take(), child.stderr.take()) else {
        kill_group(&mut child, pgid);
        return Err(ProcessError::Supervision(io::Error::other(
            "tool pipes were not created",
        )));
    };
    // A reader thread that cannot start leaves the pipes unread, so stop the
    // whole group and reap the leader before reporting the error.
    let stdout_drain = match Drain::spawn(Pipe(stdout_pipe), spec.max_capture_bytes) {
        Ok(drain) => drain,
        Err(error) => {
            kill_group(&mut child, pgid);
            return Err(ProcessError::Supervision(error));
        }
    };
    let stderr_drain = match Drain::spawn(Pipe(stderr_pipe), spec.max_capture_bytes) {
        Ok(drain) => drain,
        Err(error) => {
            kill_group(&mut child, pgid);
            let _ = stdout_drain.finish(Instant::now());
            return Err(ProcessError::Supervision(error));
        }
    };

    let start = Instant::now();
    let mut wait_ms = 2u64;
    let outcome = loop {
        if cancel.is_cancelled() {
            kill_group(&mut child, pgid);
            break Ok(WaitOutcome::Cancelled);
        }
        match leader_exited(pgid) {
            Ok(true) => {
                // The tool is done. Anything still in its group is a stray
                // descendant, so kill the group before reaping the leader.
                let _ = kill_process_group(pgid, Signal::KILL);
                break match child.wait() {
                    Ok(status) => Ok(WaitOutcome::Exited {
                        code: status.code(),
                        signal: status.signal(),
                    }),
                    Err(error) => Err(ProcessError::Supervision(error)),
                };
            }
            Ok(false) => {}
            Err(error) => {
                kill_group(&mut child, pgid);
                break Err(ProcessError::Supervision(error));
            }
        }
        let elapsed = start.elapsed();
        if elapsed >= spec.timeout {
            kill_group(&mut child, pgid);
            break Ok(WaitOutcome::TimedOut);
        }
        let remaining = spec.timeout.saturating_sub(elapsed);
        std::thread::sleep(remaining.min(Duration::from_millis(wait_ms)));
        wait_ms = (wait_ms * 2).min(25);
    };

    // The group is dead, so the pipes normally reach end of file at once. A
    // descendant that left the group with `setsid` can keep one open; stop
    // waiting for it at the deadline and keep what was captured.
    let deadline = Instant::now() + DRAIN_DEADLINE;
    let stdout: CapturedOutput = stdout_drain.finish(deadline);
    let stderr: CapturedOutput = stderr_drain.finish(deadline);

    match outcome? {
        WaitOutcome::Exited { code, signal } => Ok(ProcessExit::Exited {
            code,
            signal,
            stdout,
            stderr,
        }),
        WaitOutcome::TimedOut => Ok(ProcessExit::TimedOut),
        WaitOutcome::Cancelled => Ok(ProcessExit::Cancelled),
    }
}
