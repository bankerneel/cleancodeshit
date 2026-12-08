use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process_group};

use super::{CapturedOutput, ProcessError, ProcessExit, ProcessSpec, read_tail};
use crate::run::CancellationToken;

const GRACE_INTERVAL: Duration = Duration::from_millis(150);

enum WaitOutcome {
    Exited(Option<i32>),
    TimedOut(Duration),
    Cancelled,
}

fn kill_group(child: &mut Child, pgid: Pid) {
    // Send SIGTERM to the entire process group first while the leader is
    // un-reaped so the PGID cannot be reused, allow a short grace window,
    // then SIGKILL the group and reap the direct child.
    let _ = kill_process_group(pgid, Signal::Term);
    std::thread::sleep(GRACE_INTERVAL);
    let _ = kill_process_group(pgid, Signal::Kill);
    let _ = child.wait();
}

pub(super) fn run(
    spec: &ProcessSpec,
    cancel: &CancellationToken,
) -> Result<ProcessExit, ProcessError> {
    if cancel.is_cancelled() {
        return Ok(ProcessExit::Cancelled {
            stdout: CapturedOutput::default(),
            stderr: CapturedOutput::default(),
        });
    }

    let mut cmd = Command::new(&spec.executable);
    cmd.args(&spec.args);
    cmd.current_dir(&spec.cwd);
    cmd.env_clear();
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(ProcessError::Spawn)?;
    let raw_pid = i32::try_from(child.id())
        .map_err(|_| ProcessError::Supervision(std::io::Error::other("process id overflow")))?;
    let pgid = Pid::from_raw(raw_pid).ok_or_else(|| {
        ProcessError::Supervision(std::io::Error::other("unexpected zero process id"))
    })?;

    let max_capture = spec.max_capture_bytes;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    std::thread::scope(|scope| {
        let out_handle = scope.spawn(move || match stdout_pipe {
            Some(pipe) => read_tail(pipe, max_capture),
            None => CapturedOutput::default(),
        });
        let err_handle = scope.spawn(move || match stderr_pipe {
            Some(pipe) => read_tail(pipe, max_capture),
            None => CapturedOutput::default(),
        });

        let start = Instant::now();
        let mut wait_ms = 2u64;
        let outcome = loop {
            if cancel.is_cancelled() {
                kill_group(&mut child, pgid);
                break Ok(WaitOutcome::Cancelled);
            }
            match child.try_wait() {
                Ok(Some(status)) => break Ok(WaitOutcome::Exited(status.code())),
                Ok(None) => {}
                Err(error) => {
                    kill_group(&mut child, pgid);
                    break Err(ProcessError::Supervision(error));
                }
            }
            let elapsed = start.elapsed();
            if elapsed >= spec.timeout {
                kill_group(&mut child, pgid);
                break Ok(WaitOutcome::TimedOut(elapsed));
            }
            let remaining = spec.timeout.saturating_sub(elapsed);
            std::thread::sleep(remaining.min(Duration::from_millis(wait_ms)));
            wait_ms = (wait_ms * 2).min(25);
        };

        let stdout = out_handle.join().unwrap_or_default();
        let stderr = err_handle.join().unwrap_or_default();

        match outcome? {
            WaitOutcome::Exited(code) => Ok(ProcessExit::Exited {
                code,
                stdout,
                stderr,
            }),
            WaitOutcome::TimedOut(elapsed) => Ok(ProcessExit::TimedOut {
                elapsed,
                stdout,
                stderr,
            }),
            WaitOutcome::Cancelled => Ok(ProcessExit::Cancelled { stdout, stderr }),
        }
    })
}
