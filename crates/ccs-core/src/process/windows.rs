use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::{ChildExt, CommandExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_BROKEN_PIPE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::ReadFile;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, GetCurrentProcess, ResumeThread, WaitForSingleObject,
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

    fn terminate(&self) -> io::Result<()> {
        // SAFETY: `self.0` is a live job object handle owned by this guard.
        if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

/// How long the supervisor waits for a killed tool to be gone.
const STOP_DEADLINE: Duration = Duration::from_secs(5);

/// Ends the tool and waits a bounded time for it to be gone. With a job, the
/// whole job is terminated and the process is killed directly only if that
/// fails. Without one (the tool never joined it) the process is killed
/// directly. The first failure is reported, because a tool that may still be
/// running must not look like a clean stop.
fn stop(job: Option<&JobObject>, child: &mut Child) -> io::Result<()> {
    let mut failure = job.and_then(|job| job.terminate().err());
    if job.is_none() || failure.is_some() {
        match child.kill() {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {}
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    let deadline = Instant::now() + STOP_DEADLINE;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return failure.map_or(Ok(()), Err),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                return Err(failure.unwrap_or_else(|| {
                    io::Error::other("the tool did not stop within the deadline")
                }));
            }
            Err(error) => return Err(failure.unwrap_or(error)),
        }
    }
}

/// Stops the tool because supervision failed, and reports both the cause and,
/// if there was one, the failure to stop it.
fn abort(job: Option<&JobObject>, child: &mut Child, cause: io::Error) -> ProcessError {
    ProcessError::Supervision(match stop(job, child) {
        Ok(()) => cause,
        Err(stopping) => io::Error::other(format!(
            "{cause}; the tool could also not be stopped: {stopping}"
        )),
    })
}

/// Duplicates a process handle for a detached waiter thread, so the
/// waiter owns a handle that stays valid after the `Child` is dropped.
fn duplicate_handle(raw: HANDLE) -> io::Result<OwnedHandle> {
    let mut duplicate: HANDLE = null_mut();
    // SAFETY: both handles are the current process pseudo-handle, `raw` is
    // the live child process handle owned by the caller for this call, and
    // `duplicate` is a writable output receiving a fresh owned handle.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            raw,
            GetCurrentProcess(),
            &mut duplicate,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 || duplicate.is_null() {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: DuplicateHandle returned a fresh valid handle and
        // ownership moves to the OwnedHandle.
        Ok(unsafe { OwnedHandle::from_raw_handle(duplicate) })
    }
}

/// Keeps `pins` open until the child process handle signals exit, for the
/// case where a bounded stop wait has already given up: the pins move to
/// a detached thread that waits on a duplicated process handle without a
/// bound and drops them when it signals. If that thread cannot start, the
/// pins and handle are leaked instead, which keeps them open until this
/// process exits and the operating system closes everything. A child that
/// has already signalled (the ordinary path) needs no retention.
fn retain_pins_until_signalled(child: &mut Child, pins: &[Arc<File>]) {
    if pins.is_empty() {
        return;
    }
    match child.try_wait() {
        Ok(Some(_)) | Err(_) => return,
        Ok(None) => {}
    }
    let Ok(handle) = duplicate_handle(child.as_raw_handle()) else {
        return;
    };
    let pins: Vec<Arc<File>> = pins.to_vec();
    // The waiter gets clones; the originals stay here so that if the
    // thread cannot start they can be leaked (kept open until this
    // process exits) instead of being dropped with the failed spawn.
    let Ok(wait_handle) = handle.try_clone() else {
        std::mem::forget((handle, pins));
        return;
    };
    let wait_pins = pins.clone();
    let spawned = std::thread::Builder::new()
        .name("ccs-pins".to_owned())
        .spawn(move || {
            // SAFETY: `wait_handle` is owned by this thread for the whole
            // wait and stays valid until after the wait returns. Waiting
            // without a bound is u32::MAX milliseconds.
            unsafe {
                WaitForSingleObject(wait_handle.as_raw_handle(), u32::MAX);
            }
            drop(wait_pins);
            drop(wait_handle);
        });
    if spawned.is_err() {
        std::mem::forget((handle, pins));
    }
}

/// Resumes the primary thread of a process created with `CREATE_SUSPENDED`,
/// using the thread handle `CreateProcessW` returned for it (no thread
/// snapshot, no process ID lookup). A freshly created suspended process has a
/// suspend count of exactly one, so any other previous count means something
/// else touched the thread and the launch is refused.
///
/// `ChildExt::main_thread_handle` is stable from Rust 1.100. That is the
/// pinned toolchain for release builds and for every CI lane, so the Windows
/// build requires it even though the workspace MSRV is 1.88, which is only
/// checked on a platform where this file is not compiled. Raising the MSRV
/// for Windows is an explicit decision for the project, so the lint that would
/// flag it is silenced here and nowhere else.
#[allow(clippy::incompatible_msrv)]
pub(super) fn resume_main_thread(child: &Child) -> io::Result<()> {
    let thread = child.main_thread_handle();
    // SAFETY: the borrowed handle is the live primary thread handle of the
    // child, which stays open for as long as `child` does.
    let previous = unsafe { ResumeThread(thread.as_raw_handle()) };
    match previous {
        u32::MAX => Err(io::Error::last_os_error()),
        1 => Ok(()),
        other => Err(io::Error::other(format!(
            "the suspended tool had an unexpected suspend count of {other}"
        ))),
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
    pins: &[Arc<File>],
) -> Result<ProcessExit, ProcessError> {
    if cancel.is_cancelled() {
        return Ok(ProcessExit::Cancelled);
    }

    let job = JobObject::create().map_err(ProcessError::Supervision)?;
    // The path handed to `Command` is exactly the pinned path `run`
    // checked: `spec.executable` is the path `pin_program_file` pinned,
    // and validation has already refused anything not ending in `.exe`,
    // the one spelling process spawning uses as given.
    debug_assert!(
        spec.executable
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    );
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
        // The tool never joined the job, so it has to be killed directly.
        let failure = abort(
            None,
            &mut child,
            io::Error::other(format!(
                "could not place the tool in its job object: {error}"
            )),
        );
        retain_pins_until_signalled(&mut child, pins);
        return Err(failure);
    }
    if let Err(error) = resume_main_thread(&child) {
        let failure = abort(Some(&job), &mut child, error);
        retain_pins_until_signalled(&mut child, pins);
        return Err(failure);
    }

    let (Some(stdout_pipe), Some(stderr_pipe)) = (child.stdout.take(), child.stderr.take()) else {
        let failure = abort(
            Some(&job),
            &mut child,
            io::Error::other("tool pipes were not created"),
        );
        retain_pins_until_signalled(&mut child, pins);
        return Err(failure);
    };
    // A reader thread that cannot start leaves the pipes unread, so stop the
    // job and wait for the tool before reporting the error.
    let stdout_drain =
        match Drain::spawn(Pipe(OwnedHandle::from(stdout_pipe)), spec.max_capture_bytes) {
            Ok(drain) => drain,
            Err(error) => {
                let failure = abort(Some(&job), &mut child, error);
                retain_pins_until_signalled(&mut child, pins);
                return Err(failure);
            }
        };
    let stderr_drain =
        match Drain::spawn(Pipe(OwnedHandle::from(stderr_pipe)), spec.max_capture_bytes) {
            Ok(drain) => drain,
            Err(error) => {
                let failure = abort(Some(&job), &mut child, error);
                let _ = stdout_drain.finish(Instant::now());
                retain_pins_until_signalled(&mut child, pins);
                return Err(failure);
            }
        };

    let start = Instant::now();
    let mut wait_ms = 2u64;
    let outcome = loop {
        if cancel.is_cancelled() {
            break match stop(Some(&job), &mut child) {
                Ok(()) => Ok(WaitOutcome::Cancelled),
                Err(error) => Err(ProcessError::Supervision(error)),
            };
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // The tool is done. Kill anything it left running in the job.
                break match job.terminate() {
                    Ok(()) => Ok(WaitOutcome::Exited(status.code())),
                    Err(error) => Err(ProcessError::Supervision(error)),
                };
            }
            Ok(None) => {}
            Err(error) => break Err(abort(Some(&job), &mut child, error)),
        }
        let elapsed = start.elapsed();
        if elapsed >= spec.timeout {
            break match stop(Some(&job), &mut child) {
                Ok(()) => Ok(WaitOutcome::TimedOut),
                Err(error) => Err(ProcessError::Supervision(error)),
            };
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
    // Pins stay open until the child handle signals: on the ordinary paths
    // it already has, and after a stop deadline that gave up waiting, they
    // move to the background waiter instead of dropping here.
    retain_pins_until_signalled(&mut child, pins);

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
