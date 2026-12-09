//! Windows console calls.
//!
//! Every `unsafe` block says why it is sound. They call documented Win32
//! functions with live out-pointers and handles the process owns.

use std::ffi::OsString;
use std::io::{self, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use ccs_core::run::CancellationToken;
use windows_sys::Win32::Foundation::{FALSE, HANDLE, INVALID_HANDLE_VALUE, TRUE};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Console::{
    CONSOLE_SCREEN_BUFFER_INFO, CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetConsoleScreenBufferInfo, GetStdHandle,
    STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};

/// The state of the console's virtual terminal mode. Dropping it puts the
/// console back the way it was found.
pub struct Vt {
    pub enabled: bool,
    pub native_console: bool,
    restore: Option<(HANDLE, u32)>,
}

impl Drop for Vt {
    fn drop(&mut self) {
        if let Some((handle, mode)) = self.restore.take() {
            // SAFETY: the handle is the process's own standard output handle
            // and the mode is the value GetConsoleMode returned for it.
            unsafe { SetConsoleMode(handle, mode) };
        }
    }
}

fn stdout_handle() -> Option<HANDLE> {
    // SAFETY: GetStdHandle takes no pointers and returns the process's
    // standard output handle, null or an invalid value.
    let handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    (!handle.is_null() && handle != INVALID_HANDLE_VALUE).then_some(handle)
}

/// Turn on virtual terminal processing when standard output is a console. A
/// pipe or a file is not a console and gets no colour from here.
pub fn enable_vt() -> Vt {
    let off = Vt {
        enabled: false,
        native_console: false,
        restore: None,
    };
    let Some(handle) = stdout_handle() else {
        return off;
    };
    let mut mode = 0_u32;
    // SAFETY: handle came from GetStdHandle and mode is a live out-pointer.
    if unsafe { GetConsoleMode(handle, &mut mode) } == 0 {
        return off;
    }
    if mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0 {
        return Vt {
            enabled: true,
            native_console: true,
            restore: None,
        };
    }
    // SAFETY: handle is a console output handle and the mode only adds a flag.
    let changed = unsafe { SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) };
    if changed == 0 {
        return Vt {
            native_console: true,
            ..off
        };
    }
    Vt {
        enabled: true,
        native_console: true,
        restore: Some((handle, mode)),
    }
}

/// The visible width of the console window, or 80.
pub fn columns() -> usize {
    let Some(handle) = stdout_handle() else {
        return 80;
    };
    // SAFETY: the structure is plain integers, so all zeroes is a valid value.
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: handle came from GetStdHandle and info is a live out-pointer.
    if unsafe { GetConsoleScreenBufferInfo(handle, &mut info) } == 0 {
        return 80;
    }
    let width = i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1;
    usize::try_from(width)
        .ok()
        .filter(|w| *w > 20)
        .unwrap_or(80)
}

static CANCEL: OnceLock<CancellationToken> = OnceLock::new();
static PRESSES: AtomicU32 = AtomicU32::new(0);
static REGISTERED: AtomicBool = AtomicBool::new(false);

/// Make Ctrl+C, Ctrl+Break and closing the console raise `cancel` instead of
/// ending the process. While items are being removed every press only asks
/// again, so the run ends on its own and prints what it did. Outside removal a
/// second press stops at once, so a stuck scan or prompt can always be left.
/// The cursor is shown again on that path.
///
/// Returns whether Windows accepted the handler. Without it Ctrl+C would end
/// the process in the middle of a removal, so the caller must not clean.
pub fn install_ctrl_handler(cancel: CancellationToken) -> bool {
    if CANCEL.set(cancel).is_err() {
        return REGISTERED.load(Ordering::SeqCst);
    }
    // SAFETY: on_ctrl matches the handler signature and lives for the whole
    // process. Windows calls it on its own thread.
    let registered = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), TRUE) } != 0;
    REGISTERED.store(registered, Ordering::SeqCst);
    registered
}

extern "system" fn on_ctrl(kind: u32) -> i32 {
    if !matches!(kind, CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT) {
        return FALSE;
    }
    let earlier = PRESSES.fetch_add(1, Ordering::SeqCst);
    // Every press asks the run to stop, so the cancellation is cooperative
    // whatever happens next.
    if let Some(cancel) = CANCEL.get() {
        cancel.cancel();
    }
    if super::press_action(earlier, super::deleting()) == super::Press::ForceExit {
        // The writes are fallible on purpose: a closed or broken stream must
        // not panic inside a console handler.
        if super::animating() {
            let _ = io::stdout().write_all(b"\x1b[?25h");
        }
        let _ = writeln!(
            io::stderr(),
            "\nStopped. Run a scan again to see what is left."
        );
        std::process::exit(130);
    }
    TRUE
}

/// `%LOCALAPPDATA%` from the known folder API, not the environment, so a
/// changed variable cannot move the log.
pub fn local_app_data() -> Option<PathBuf> {
    let mut buffer = null_mut();
    // SAFETY: buffer is a writable out-pointer. A successful call stores a
    // task-allocated string there, which this function frees.
    let status = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_LocalAppData,
            KF_FLAG_DONT_VERIFY as u32,
            null_mut(),
            &mut buffer,
        )
    };
    let path = if status >= 0 && !buffer.is_null() {
        // SAFETY: a successful call returns a NUL-terminated UTF-16 string,
        // which is copied before it is freed.
        let units: Vec<u16> = unsafe {
            (0..)
                .map(|at| *buffer.add(at))
                .take_while(|unit| *unit != 0)
                .collect()
        };
        Some(PathBuf::from(OsString::from_wide(&units)))
    } else {
        None
    };
    // SAFETY: SHGetKnownFolderPath allocates with the COM task allocator, and
    // a null pointer is valid to free.
    unsafe { CoTaskMemFree(buffer.cast()) };
    path.filter(|path| path.is_absolute())
}
