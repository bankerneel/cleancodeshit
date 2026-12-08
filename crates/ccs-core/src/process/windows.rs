use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::ReadFile;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
};

use super::{
    CapturedOutput, DRAIN_DEADLINE, Drain, PipeStep, PollRead, ProcessError, ProcessExit,
    ProcessSpec,
};
use crate::run::CancellationToken;

/// A Job Object that kills every process in it when the handle closes. The
/// job allows no breakaway, so a descendant cannot leave it.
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
        // Only KILL_ON_JOB_CLOSE is set. BREAKAWAY_OK and SILENT_BREAKAWAY_OK
        // stay clear, so no process in the job can escape it.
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

/// Resumes the one thread of a process created with `CREATE_SUSPENDED`. The
/// standard library does not expose the primary thread handle, so find it by
/// owner process ID in a thread snapshot. The process is suspended and the
/// caller holds its handle, so the ID cannot belong to anything else.
fn resume_main_thread(pid: u32) -> io::Result<()> {
    // SAFETY: TH32CS_SNAPTHREAD with process ID zero snapshots every thread.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `snapshot` is a fresh valid handle that this guard now owns.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };

    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..THREADENTRY32::default()
    };
    // SAFETY: `entry` is writable with `dwSize` set as the API requires.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;
    let mut resumed = false;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: Plain handle open with the one right needed to resume.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `thread` is a live handle with THREAD_SUSPEND_RESUME.
            let previous = unsafe { ResumeThread(thread) };
            let resume_error = io::Error::last_os_error();
            // SAFETY: `thread` was opened above and is closed exactly once.
            unsafe { CloseHandle(thread) };
            if previous == u32::MAX {
                return Err(resume_error);
            }
            resumed = true;
        }
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        // SAFETY: Same writable entry as above.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other(
            "the suspended tool has no thread to resume",
        ))
    }
}

/// An anonymous pipe read end polled with `PeekNamedPipe`, so a reader never
/// blocks inside `ReadFile` and can always be stopped.
struct Pipe(OwnedHandle);

impl PollRead for Pipe {
    fn poll_read(&mut self, buf: &mut [u8], wait: Duration) -> io::Result<PipeStep> {
        let mut available = 0u32;
        // SAFETY: The handle is a live pipe read end and only the available
        // byte count output is requested.
        let peeked = unsafe {
            PeekNamedPipe(
                self.0.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        };
        if peeked == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                Ok(PipeStep::Eof)
            } else {
                Err(error)
            };
        }
        if available == 0 {
            std::thread::sleep(wait.min(Duration::from_millis(10)));
            return Ok(PipeStep::Idle);
        }
        let want = (available as usize).min(buf.len()) as u32;
        let mut read = 0u32;
        // SAFETY: `buf` is writable for `want` bytes, and the bytes are
        // already buffered in the pipe, so the call does not block.
        let ok = unsafe {
            ReadFile(
                self.0.as_raw_handle(),
                buf.as_mut_ptr().cast(),
                want,
                &mut read,
                null_mut(),
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                Ok(PipeStep::Eof)
            } else {
                Err(error)
            };
        }
        Ok(if read == 0 {
            PipeStep::Eof
        } else {
            PipeStep::Data(read as usize)
        })
    }
}

enum WaitOutcome {
    Exited(Option<i32>),
    TimedOut,
    Cancelled,
}

pub(super) fn run(
    spec: &ProcessSpec,
    workdir: &Path,
    cancel: &CancellationToken,
) -> Result<ProcessExit, ProcessError> {
    if cancel.is_cancelled() {
        return Ok(ProcessExit::Cancelled);
    }

    let job = JobObject::create().map_err(ProcessError::Supervision)?;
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
    // Start suspended so the process is inside the job before it can run a
    // single instruction, and so cannot start a descendant that escapes it.
    cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);

    let mut child = cmd.spawn().map_err(ProcessError::Spawn)?;
    if let Err(error) = job.assign(child.as_raw_handle()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(ProcessError::Supervision(io::Error::other(format!(
            "could not place the tool in its job object: {error}"
        ))));
    }
    if let Err(error) = resume_main_thread(child.id()) {
        job.terminate();
        let _ = child.wait();
        return Err(ProcessError::Supervision(error));
    }

    let (Some(stdout_pipe), Some(stderr_pipe)) = (child.stdout.take(), child.stderr.take()) else {
        job.terminate();
        let _ = child.wait();
        return Err(ProcessError::Supervision(io::Error::other(
            "tool pipes were not created",
        )));
    };
    let stdout_drain = Drain::spawn(Pipe(OwnedHandle::from(stdout_pipe)), spec.max_capture_bytes);
    let stderr_drain = Drain::spawn(Pipe(OwnedHandle::from(stderr_pipe)), spec.max_capture_bytes);

    let start = Instant::now();
    let mut wait_ms = 2u64;
    let outcome = loop {
        if cancel.is_cancelled() {
            job.terminate();
            let _ = child.wait();
            break Ok(WaitOutcome::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // The tool is done. Kill anything it left running in the job.
                job.terminate();
                break Ok(WaitOutcome::Exited(status.code()));
            }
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
            break Ok(WaitOutcome::TimedOut);
        }
        let remaining = spec.timeout.saturating_sub(elapsed);
        std::thread::sleep(remaining.min(Duration::from_millis(wait_ms)));
        wait_ms = (wait_ms * 2).min(25);
    };

    // The job is dead, so the pipes normally reach end of file at once.
    // Dropping `job` closes the handle too, and KILL_ON_JOB_CLOSE covers any
    // process that was added late. A holder outside the job is abandoned at
    // the deadline.
    let deadline = Instant::now() + DRAIN_DEADLINE;
    let stdout: CapturedOutput = stdout_drain.finish(deadline);
    let stderr: CapturedOutput = stderr_drain.finish(deadline);
    drop(job);

    match outcome? {
        WaitOutcome::Exited(code) => Ok(ProcessExit::Exited {
            code,
            signal: None,
            stdout,
            stderr,
        }),
        WaitOutcome::TimedOut => Ok(ProcessExit::TimedOut),
        WaitOutcome::Cancelled => Ok(ProcessExit::Cancelled),
    }
}
