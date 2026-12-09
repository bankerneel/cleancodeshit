//! Native administrator confirmation dialog inside the elevated helper.
//!
//! Safety-critical decisions must never rest on consent bytes minted by the
//! unprivileged caller alone. After full handle, identity, catalog-scope, and
//! `NotElevatedWork` validation inside the elevated process, this dialog
//! presents the validated count, total size, and up to 10 entry paths directly
//! to the administrator with `Delete` and `Cancel` buttons (`Cancel` default),
//! owned by no user-supplied window.

#[cfg(all(feature = "ci-autoconfirm", not(debug_assertions)))]
compile_error!("`ci-autoconfirm` feature must never be compiled into release builds");

use std::cell::Cell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HCBT_ACTIVATE, HHOOK, IDCANCEL, IDOK, MB_DEFBUTTON2, MB_ICONWARNING,
    MB_OKCANCEL, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW, SetDlgItemTextW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_CBT,
};

use crate::elevated_delete::{HelperError, HelperResult};

pub(super) const MAX_DIALOG_PREVIEW_PATHS: usize = 10;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ConfirmationSummary {
    pub entry_count: usize,
    pub total_bytes: u64,
    pub preview_paths: Vec<String>,
}

pub(super) fn format_iec_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

pub(super) fn format_confirmation_message(summary: &ConfirmationSummary) -> String {
    let noun = if summary.entry_count == 1 {
        "entry"
    } else {
        "entries"
    };
    let mut text = format!(
        "Clean Code Shit verified {} {} ({}) that require administrator rights.\n\nValidated entries:\n",
        summary.entry_count,
        noun,
        format_iec_bytes(summary.total_bytes),
    );
    for path in summary.preview_paths.iter().take(MAX_DIALOG_PREVIEW_PATHS) {
        text.push_str("  - ");
        text.push_str(path);
        text.push('\n');
    }
    let extra = summary
        .entry_count
        .saturating_sub(summary.preview_paths.len().min(MAX_DIALOG_PREVIEW_PATHS));
    if extra > 0 {
        let more_noun = if extra == 1 { "entry" } else { "entries" };
        text.push_str(&format!("  ...and {extra} more {more_noun}.\n"));
    }
    text.push_str(
        "\nThese entries will be deleted permanently (not moved to the Recycle Bin). Select Delete to continue, or Cancel to leave everything untouched.",
    );
    text
}

fn wide_nul(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain([0]).collect()
}

thread_local! {
    static CURRENT_CBT_HOOK: Cell<HHOOK> = const { Cell::new(null_mut()) };
}

struct HookGuard(HHOOK);

impl Drop for HookGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            CURRENT_CBT_HOOK.with(|slot| slot.set(null_mut()));
            // SAFETY: self.0 is a live thread hook handle created on this thread.
            unsafe { UnhookWindowsHookEx(self.0) };
        }
    }
}

unsafe extern "system" fn relabel_dialog_buttons(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code == HCBT_ACTIVATE as i32 {
        let hwnd = wparam as HWND;
        let delete_label = wide_nul("Delete");
        // SAFETY: hwnd is the newly activated MessageBoxW window on this thread.
        unsafe {
            SetDlgItemTextW(hwnd, IDOK, delete_label.as_ptr());
        }
    }
    let hook = CURRENT_CBT_HOOK.with(Cell::get);
    // SAFETY: forwarding hook parameters cleanly as documented for CallNextHookEx.
    unsafe { CallNextHookEx(hook, code, wparam, lparam) }
}

pub(super) fn native_confirm_dialog(summary: &ConfirmationSummary) -> HelperResult<bool> {
    let body = wide_nul(&format_confirmation_message(summary));
    let title = wide_nul("Clean Code Shit - Confirm Administrator Deletion");

    // SAFETY: GetCurrentThreadId returns the calling OS thread ID.
    let thread_id = unsafe { GetCurrentThreadId() };
    // SAFETY: WH_CBT hook runs only for our own thread while MessageBoxW is active.
    let hook =
        unsafe { SetWindowsHookExW(WH_CBT, Some(relabel_dialog_buttons), null_mut(), thread_id) };
    let _guard = if !hook.is_null() {
        CURRENT_CBT_HOOK.with(|slot| slot.set(hook));
        Some(HookGuard(hook))
    } else {
        None
    };

    // SAFETY: null owner window (`null_mut()`), NUL-terminated UTF-16 buffers,
    // `MB_DEFBUTTON2` keeps Cancel focused by default.
    let choice = unsafe {
        MessageBoxW(
            null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST,
        )
    };
    if choice == 0 {
        return Err(HelperError::Refused(
            "the Windows administrator confirmation dialog could not be shown",
        ));
    }
    let _ = IDCANCEL;
    let _ = null::<u16>();
    Ok(choice == IDOK)
}

#[cfg(all(feature = "ci-autoconfirm", debug_assertions))]
pub(super) fn default_confirmer(summary: &ConfirmationSummary) -> HelperResult<bool> {
    let _ = summary;
    // Compile-time feature-gated fixture marker checked missing in release builds.
    let _marker = std::hint::black_box("CCS_CI_AUTOCONFIRM_ACTIVE_MARKER");
    Ok(true)
}

#[cfg(not(all(feature = "ci-autoconfirm", debug_assertions)))]
pub(super) fn default_confirmer(summary: &ConfirmationSummary) -> HelperResult<bool> {
    native_confirm_dialog(summary)
}
