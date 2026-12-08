use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::ptr::null;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::{CapturedOutput, ProcessError, ProcessExit, ProcessSpec, read_tail};
use crate::run::CancellationToken;

struct JobObject(OwnedHandle);

impl JobObject {
    fn create() -> io::Result<Self> {
        // SAFETY: Null security attributes and null name create an unnamed
        // private job object owned by this handle.
        let raw: HANDLE = unsafe { CreateJobObjectW(null(), null()) };
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a fresh valid handle from CreateJobObjectW.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };

        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is an initialized JOBOBJECT_EXTENDED_LIMIT_INFORMATION
        // matching JobObjectExtendedLimitInformation and its byte size.
        let ok = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    fn assign(&self, process: HANDLE) -> io::Result<()> {
        // SAFETY: Both `self.0` and `process` are live kernel handles for the
        // duration of this call.
        let ok = unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn terminate(&self) {
        // SAFETY: `self.0` is a live job object handle owned by this guard.
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
    }
}

enum WaitOutcome {
    Exited(Option<i32>),
    TimedOut(Duration),
    Cancelled,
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

    let job = JobObject::create().map_err(ProcessError::Supervision)?;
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
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(ProcessError::Spawn)?;
    if let Err(error) = job.assign(child.as_raw_handle()) {
        match child.try_wait() {
            Ok(Some(_)) => {}
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProcessError::Supervision(error));
            }
        }
    }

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
                job.terminate();
                let _ = child.wait();
                break Ok(WaitOutcome::Cancelled);
            }
            match child.try_wait() {
                Ok(Some(status)) => break Ok(WaitOutcome::Exited(status.code())),
                Ok(None) => {}
                Err(error) => {
                    job.terminate();
                    let _ = child.wait();
                    break Err(ProcessError::Supervision(error));
                }
            }
            let elapsed = start.elapsed();
            if elapsed >= spec.timeout {
                job.terminate();
                let _ = child.wait();
                break Ok(WaitOutcome::TimedOut(elapsed));
            }
            let remaining = spec.timeout.saturating_sub(elapsed);
            std::thread::sleep(remaining.min(Duration::from_millis(wait_ms)));
            wait_ms = (wait_ms * 2).min(25);
        };

        // Dropping `job` closes the handle and triggers KILL_ON_JOB_CLOSE so no
        // lingering descendant can keep stdout/stderr pipes open during join.
        drop(job);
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
