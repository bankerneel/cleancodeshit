//! Native administrator confirmation dialog inside the elevated helper.
//!
//! Safety-critical decisions must never rest on consent bytes minted by the
//! unprivileged caller alone. After full handle, identity, catalog-scope, and
//! `NotElevatedWork` validation inside the elevated process, this dialog
//! displays the authenticated requester, handle-measured byte total, and EVERY
//! validated entry path inside a native scrollable read-only view, with
//! `Cancel` as default and `Delete` requiring explicit administrator action,
//! owned by no user-supplied window and bounded by the remaining snapshot TTL.

#[cfg(all(feature = "ci-autoconfirm", not(debug_assertions)))]
compile_error!("`ci-autoconfirm` feature must never be compiled into release builds");

use std::cell::Cell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, DS_CENTER, DS_MODALFRAME, DS_SETFONT, DialogBoxIndirectParamW,
    ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, EndDialog, GWLP_USERDATA,
    GetDlgItem, GetWindowLongPtrW, GetWindowTextLengthW, IDCANCEL, IDOK, KillTimer,
    SendDlgItemMessageW, SetDlgItemTextW, SetTimer, SetWindowLongPtrW, WM_CLOSE, WM_COMMAND,
    WM_INITDIALOG, WM_TIMER, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_TOPMOST, WS_HSCROLL, WS_POPUP,
    WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::elevated_delete::{HelperError, HelperResult};

pub(super) const ID_HEADER: i32 = 100;
pub(super) const ID_PATHS: i32 = 101;
pub(super) const ID_FOOTER: i32 = 102;
const TIMER_DEADLINE: usize = 1;
const TIMER_WATCH: usize = 2;
const WATCH_INTERVAL_MS: u32 = 200;
/// Delete stays disabled this long, so a click meant for the window that was
/// there before cannot land on it.
pub(super) const DELETE_DELAY: Duration = Duration::from_secs(1);
const EM_SETLIMITTEXT: u32 = 0x00C5;
const SS_LEFT_STYLE: u32 = 0x0000_0000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ConfirmationSummary {
    pub requester: String,
    pub entry_count: usize,
    pub total_bytes: u64,
    pub all_paths: Vec<String>,
    pub remaining_secs: u64,
    pub deadline: Instant,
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

pub(super) fn format_confirmation_header(summary: &ConfirmationSummary) -> String {
    let noun = if summary.entry_count == 1 {
        "entry"
    } else {
        "entries"
    };
    format!(
        "Requester: {}\r\nClean Code Shit verified {} {} ({} total from open handles) requiring administrator rights. Every validated path is listed below:",
        summary.requester,
        summary.entry_count,
        noun,
        format_iec_bytes(summary.total_bytes),
    )
}

pub(super) fn format_confirmation_paths(summary: &ConfirmationSummary) -> String {
    summary.all_paths.join("\r\n")
}

pub(super) fn format_confirmation_footer(summary: &ConfirmationSummary) -> String {
    let mins = summary.remaining_secs.div_ceil(60).max(1);
    format!(
        "Permanent deletion (not Recycle Bin). This request expires in {mins} min. Click Delete to confirm, or Cancel to keep everything untouched."
    )
}

#[cfg(test)]
pub(super) fn format_confirmation_message(summary: &ConfirmationSummary) -> String {
    format!(
        "{}\r\n\r\n{}\r\n\r\n{}",
        format_confirmation_header(summary),
        format_confirmation_paths(summary),
        format_confirmation_footer(summary),
    )
}

fn wide_nul(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain([0]).collect()
}

pub(super) struct DialogTemplateBuilder {
    words: Vec<u16>,
}

impl DialogTemplateBuilder {
    fn align_dword(&mut self) {
        if !self.words.len().is_multiple_of(2) {
            self.words.push(0);
        }
    }

    fn push_u16(&mut self, value: u16) {
        self.words.push(value);
    }

    fn push_i16(&mut self, value: i16) {
        self.words.push(value as u16);
    }

    fn push_u32(&mut self, value: u32) {
        self.words.push((value & 0xFFFF) as u16);
        self.words.push((value >> 16) as u16);
    }

    fn push_wstr(&mut self, text: &str) {
        self.words.extend(OsStr::new(text).encode_wide());
        self.words.push(0);
    }

    #[allow(clippy::too_many_arguments)]
    fn push_item(
        &mut self,
        style: u32,
        x: i16,
        y: i16,
        cx: i16,
        cy: i16,
        id: u16,
        atom: u16,
        text: &str,
    ) {
        self.align_dword();
        self.push_u32(style);
        self.push_u32(0);
        self.push_i16(x);
        self.push_i16(y);
        self.push_i16(cx);
        self.push_i16(cy);
        self.push_u16(id);
        self.push_u16(0xFFFF);
        self.push_u16(atom);
        self.push_wstr(text);
        self.push_u16(0);
    }

    pub(super) fn build_confirmation_template() -> Vec<u16> {
        let mut builder = Self {
            words: Vec::with_capacity(256),
        };
        let dialog_style = DS_MODALFRAME as u32
            | DS_CENTER as u32
            | DS_SETFONT as u32
            | WS_POPUP
            | WS_CAPTION
            | WS_SYSMENU
            | WS_VISIBLE;
        builder.push_u32(dialog_style);
        builder.push_u32(WS_EX_TOPMOST);
        builder.push_u16(5);
        builder.push_i16(0);
        builder.push_i16(0);
        builder.push_i16(360);
        builder.push_i16(240);
        builder.push_u16(0);
        builder.push_u16(0);
        builder.push_wstr("Clean Code Shit - Confirm Administrator Deletion");
        builder.push_u16(9);
        builder.push_wstr("Segoe UI");

        builder.push_item(
            SS_LEFT_STYLE | WS_CHILD | WS_VISIBLE,
            8,
            8,
            344,
            30,
            ID_HEADER as u16,
            0x0082,
            "",
        );
        builder.push_item(
            ES_MULTILINE as u32
                | ES_READONLY as u32
                | ES_AUTOVSCROLL as u32
                | ES_AUTOHSCROLL as u32
                | WS_VSCROLL
                | WS_HSCROLL
                | WS_BORDER
                | WS_TABSTOP
                | WS_CHILD
                | WS_VISIBLE,
            8,
            42,
            344,
            142,
            ID_PATHS as u16,
            0x0081,
            "",
        );
        builder.push_item(
            SS_LEFT_STYLE | WS_CHILD | WS_VISIBLE,
            8,
            190,
            344,
            22,
            ID_FOOTER as u16,
            0x0082,
            "",
        );
        builder.push_item(
            BS_DEFPUSHBUTTON as u32 | WS_TABSTOP | WS_CHILD | WS_VISIBLE,
            224,
            218,
            60,
            14,
            IDCANCEL as u16,
            0x0080,
            "Cancel",
        );
        builder.push_item(
            BS_PUSHBUTTON as u32 | WS_TABSTOP | WS_CHILD | WS_VISIBLE,
            292,
            218,
            60,
            14,
            IDOK as u16,
            0x0080,
            "Delete",
        );
        builder.words
    }
}

pub(super) struct DialogState<'a> {
    /// Whether the app asked to stop or went away.
    stop: &'a dyn Fn() -> bool,
    shown_at: Cell<Option<Instant>>,
    armed: Cell<bool>,
    header: Vec<u16>,
    paths: Vec<u16>,
    footer: Vec<u16>,
    expected_paths_len: usize,
    deadline: Instant,
    deadline_ms: u32,
    pub(super) initialized: Cell<bool>,
    pub(super) init_failed: Cell<bool>,
    pub(super) expired: Cell<bool>,
}

pub(super) trait DialogOps {
    fn has_control(&self, control_id: i32) -> bool;
    fn set_item_text(&self, control_id: i32, text: &[u16]) -> bool;
    fn set_edit_limit_unlimited(&self, control_id: i32);
    fn item_text_utf16_len(&self, control_id: i32) -> Option<usize>;
    fn start_deadline_timer(&self, deadline_ms: u32) -> bool;
    fn kill_deadline_timer(&self);
    fn end_dialog(&self, result: isize);
    fn allow_delete(&self, allowed: bool);
    fn monotonic_now(&self) -> Instant;
}

struct Win32DialogOps {
    hwnd: HWND,
}

impl DialogOps for Win32DialogOps {
    fn has_control(&self, control_id: i32) -> bool {
        // SAFETY: `self.hwnd` is a valid dialog handle inside `confirm_dialog_proc`.
        !unsafe { GetDlgItem(self.hwnd, control_id) }.is_null()
    }

    fn set_item_text(&self, control_id: i32, text: &[u16]) -> bool {
        // SAFETY: `self.hwnd` is valid and `text` is NUL-terminated UTF-16.
        unsafe { SetDlgItemTextW(self.hwnd, control_id, text.as_ptr()) != 0 }
    }

    fn set_edit_limit_unlimited(&self, control_id: i32) {
        // SAFETY: `self.hwnd` is a live dialog handle.
        unsafe {
            SendDlgItemMessageW(self.hwnd, control_id, EM_SETLIMITTEXT, 0, 0);
        }
    }

    fn item_text_utf16_len(&self, control_id: i32) -> Option<usize> {
        // SAFETY: `self.hwnd` is a live dialog handle; we check `is_null()` before dereferencing.
        let control = unsafe { GetDlgItem(self.hwnd, control_id) };
        if control.is_null() {
            return None;
        }
        // SAFETY: `control` is a non-null child control handle owned by `self.hwnd`.
        let len = unsafe { GetWindowTextLengthW(control) };
        usize::try_from(len).ok()
    }

    fn start_deadline_timer(&self, deadline_ms: u32) -> bool {
        // SAFETY: `self.hwnd` is a live dialog handle.
        unsafe {
            SetTimer(self.hwnd, TIMER_DEADLINE, deadline_ms.max(1), None) != 0
                && SetTimer(self.hwnd, TIMER_WATCH, WATCH_INTERVAL_MS, None) != 0
        }
    }

    fn kill_deadline_timer(&self) {
        // SAFETY: `self.hwnd` is a live dialog handle.
        unsafe {
            KillTimer(self.hwnd, TIMER_DEADLINE);
            KillTimer(self.hwnd, TIMER_WATCH);
        }
    }

    fn end_dialog(&self, result: isize) {
        // SAFETY: `self.hwnd` is a live modal dialog handle.
        unsafe {
            EndDialog(self.hwnd, result);
        }
    }

    fn allow_delete(&self, allowed: bool) {
        // SAFETY: `self.hwnd` is a live dialog handle; a null control is skipped.
        unsafe {
            let button = GetDlgItem(self.hwnd, IDOK);
            if !button.is_null() {
                EnableWindow(button, i32::from(allowed));
            }
        }
    }

    fn monotonic_now(&self) -> Instant {
        Instant::now()
    }
}

impl<'a> DialogState<'a> {
    pub(super) fn from_summary_at(
        summary: &ConfirmationSummary,
        now: Instant,
        stop: &'a dyn Fn() -> bool,
    ) -> Self {
        let paths = wide_nul(&format_confirmation_paths(summary));
        let expected_paths_len = paths.len().saturating_sub(1);
        let remaining = summary.deadline.saturating_duration_since(now);
        let deadline_ms = if remaining.is_zero() {
            0
        } else {
            remaining.as_millis().clamp(1, i32::MAX as u128) as u32
        };
        Self {
            stop,
            shown_at: Cell::new(None),
            armed: Cell::new(false),
            header: wide_nul(&format_confirmation_header(summary)),
            paths,
            footer: wide_nul(&format_confirmation_footer(summary)),
            expected_paths_len,
            deadline: summary.deadline,
            deadline_ms,
            initialized: Cell::new(false),
            init_failed: Cell::new(false),
            expired: Cell::new(false),
        }
    }

    pub(super) fn handle_init(&self, ops: &impl DialogOps) -> bool {
        if self.deadline_ms == 0 || ops.monotonic_now() > self.deadline {
            self.expired.set(true);
            self.fail_init(ops);
            return false;
        }
        if !ops.has_control(ID_HEADER)
            || !ops.has_control(ID_PATHS)
            || !ops.has_control(ID_FOOTER)
            || !ops.set_item_text(ID_HEADER, &self.header)
            || !ops.set_item_text(ID_FOOTER, &self.footer)
        {
            self.fail_init(ops);
            return false;
        }
        ops.set_edit_limit_unlimited(ID_PATHS);
        if !ops.set_item_text(ID_PATHS, &self.paths)
            || ops.item_text_utf16_len(ID_PATHS) != Some(self.expected_paths_len)
            || !ops.start_deadline_timer(self.deadline_ms)
        {
            self.fail_init(ops);
            return false;
        }
        ops.allow_delete(false);
        self.shown_at.set(Some(ops.monotonic_now()));
        self.initialized.set(true);
        self.init_failed.set(false);
        true
    }

    fn fail_init(&self, ops: &impl DialogOps) {
        self.initialized.set(false);
        self.init_failed.set(true);
        ops.kill_deadline_timer();
        ops.end_dialog(IDCANCEL as isize);
    }

    pub(super) fn handle_timer(&self, ops: &impl DialogOps) {
        self.expired.set(true);
        ops.kill_deadline_timer();
        ops.end_dialog(IDCANCEL as isize);
    }

    /// Runs a few times per second while the list is open.
    pub(super) fn handle_watch(&self, ops: &impl DialogOps) {
        if (self.stop)() {
            ops.kill_deadline_timer();
            ops.end_dialog(IDCANCEL as isize);
            return;
        }
        let ready = self.shown_at.get().is_some_and(|shown| {
            ops.monotonic_now().saturating_duration_since(shown) >= DELETE_DELAY
        });
        if ready && !self.armed.get() {
            self.armed.set(true);
            ops.allow_delete(true);
        }
    }

    pub(super) fn handle_command(&self, control_id: i32, ops: &impl DialogOps) -> bool {
        if control_id == IDOK {
            if self.can_confirm() && !self.armed.get() && ops.monotonic_now() <= self.deadline {
                return true;
            }
            ops.kill_deadline_timer();
            if ops.monotonic_now() > self.deadline {
                self.expired.set(true);
                ops.end_dialog(IDCANCEL as isize);
                return true;
            }
            let result = if self.can_confirm() { IDOK } else { IDCANCEL };
            ops.end_dialog(result as isize);
            return true;
        }
        if control_id == IDCANCEL {
            ops.kill_deadline_timer();
            ops.end_dialog(IDCANCEL as isize);
            return true;
        }
        false
    }

    fn can_confirm(&self) -> bool {
        self.initialized.get() && !self.init_failed.get() && !self.expired.get()
    }
}

pub(super) fn resolve_dialog_outcome(
    initialized: bool,
    init_failed: bool,
    expired: bool,
    choice: isize,
) -> HelperResult<bool> {
    if expired {
        return Err(HelperError::Consent(
            "the consent record has expired; scan again",
        ));
    }
    if init_failed || !initialized {
        return Err(HelperError::Refused(
            "the Windows administrator confirmation dialog failed to initialize safely",
        ));
    }
    if choice == IDOK as isize {
        Ok(true)
    } else if choice == IDCANCEL as isize {
        Ok(false)
    } else {
        Err(HelperError::Refused(
            "the Windows administrator confirmation dialog could not be shown",
        ))
    }
}

unsafe extern "system" fn confirm_dialog_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    let ops = Win32DialogOps { hwnd };
    match msg {
        WM_INITDIALOG => {
            if lparam == 0 {
                ops.end_dialog(IDCANCEL as isize);
                return 0;
            }
            // SAFETY: lparam was passed cleanly from DialogBoxIndirectParamW for this modal call.
            let state = unsafe { &*(lparam as *const DialogState) };
            // SAFETY: storing pointer cleanly in hwnd GWLP_USERDATA while modal dialog runs.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam) };
            isize::from(state.handle_init(&ops))
        }
        WM_TIMER if wparam == TIMER_DEADLINE => {
            // SAFETY: GWLP_USERDATA holds our live DialogState pointer if initialized.
            let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            if raw != 0 {
                // SAFETY: DialogState outlives the modal dialog loop.
                let state = unsafe { &*(raw as *const DialogState) };
                state.handle_timer(&ops);
            } else {
                ops.kill_deadline_timer();
                ops.end_dialog(IDCANCEL as isize);
            }
            1
        }
        WM_TIMER if wparam == TIMER_WATCH => {
            // SAFETY: GWLP_USERDATA holds our live DialogState pointer if initialized.
            let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            if raw != 0 {
                // SAFETY: DialogState outlives the modal dialog loop.
                let state = unsafe { &*(raw as *const DialogState) };
                state.handle_watch(&ops);
            }
            1
        }
        WM_COMMAND => {
            let control_id = (wparam & 0xFFFF) as i32;
            // SAFETY: GWLP_USERDATA holds our live DialogState pointer if initialized.
            let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            if raw == 0 {
                if control_id == IDOK || control_id == IDCANCEL {
                    ops.kill_deadline_timer();
                    ops.end_dialog(IDCANCEL as isize);
                    return 1;
                }
                return 0;
            }
            // SAFETY: DialogState outlives the modal dialog loop.
            let state = unsafe { &*(raw as *const DialogState) };
            isize::from(state.handle_command(control_id, &ops))
        }
        WM_CLOSE => {
            ops.kill_deadline_timer();
            ops.end_dialog(IDCANCEL as isize);
            1
        }
        _ => 0,
    }
}

/// Show the list and wait for an answer. `stop` closes it as if Cancel was pressed.
pub(super) fn native_confirm_dialog(
    summary: &ConfirmationSummary,
    stop: &dyn Fn() -> bool,
) -> HelperResult<bool> {
    let now = Instant::now();
    if summary.remaining_secs == 0 || now > summary.deadline {
        return Err(HelperError::Consent(
            "the consent record has expired; scan again",
        ));
    }
    let template = DialogTemplateBuilder::build_confirmation_template();
    let state = DialogState::from_summary_at(summary, now, stop);
    // SAFETY: `template` is DWORD-aligned DLGTEMPLATE storage, `hwndParent` is
    // null (unowned), and `state` outlives the synchronous modal loop.
    let choice = unsafe {
        DialogBoxIndirectParamW(
            null_mut(),
            template.as_ptr().cast(),
            null_mut(),
            Some(confirm_dialog_proc),
            (&state as *const DialogState) as LPARAM,
        )
    };
    let timed_out = state.expired.get() || Instant::now() > state.deadline;
    resolve_dialog_outcome(
        state.initialized.get(),
        state.init_failed.get(),
        timed_out,
        choice,
    )
}

#[cfg(all(feature = "ci-autoconfirm", debug_assertions))]
pub(super) fn default_confirmer(
    summary: &ConfirmationSummary,
    _stop: &dyn Fn() -> bool,
) -> HelperResult<bool> {
    if summary.remaining_secs == 0 || Instant::now() > summary.deadline {
        return Err(HelperError::Consent(
            "the consent record has expired; scan again",
        ));
    }
    // Compile-time feature-gated fixture marker checked missing in release builds.
    let _marker = std::hint::black_box("CCS_CI_AUTOCONFIRM_ACTIVE_MARKER");
    Ok(true)
}

#[cfg(not(all(feature = "ci-autoconfirm", debug_assertions)))]
pub(super) fn default_confirmer(
    summary: &ConfirmationSummary,
    stop: &dyn Fn() -> bool,
) -> HelperResult<bool> {
    native_confirm_dialog(summary, stop)
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetDlgItemTextW, IsWindowVisible, PostMessageW,
    };

    use super::*;

    const TITLE: &str = "Clean Code Shit - Confirm Administrator Deletion";

    fn summary(count: usize, open_for: Duration) -> ConfirmationSummary {
        ConfirmationSummary {
            requester: r"TESTPC\alice (S-1-5-21-1)".to_owned(),
            entry_count: count,
            total_bytes: 4096,
            all_paths: (0..count)
                .map(|index| format!(r"C:\Users\alice\.bun\install\cache\entry-{index}.bin"))
                .collect(),
            remaining_secs: open_for.as_secs().max(1),
            deadline: Instant::now() + open_for,
        }
    }

    /// Open the real window, read its list and press one of its buttons.
    fn press(count: usize, button: i32) -> HelperResult<bool> {
        let summary = summary(count, Duration::from_secs(60));
        let expected = format_confirmation_paths(&summary);
        std::thread::scope(|scope| {
            let dialog = scope.spawn(|| native_confirm_dialog(&summary, &|| false));
            let title = wide_nul(TITLE);
            let patience = Instant::now() + Duration::from_secs(20);
            let window = loop {
                // SAFETY: title is a live NUL-terminated string.
                let window = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
                // SAFETY: a null or closed window reads as not visible.
                if !window.is_null() && unsafe { IsWindowVisible(window) } != 0 {
                    break window;
                }
                assert!(Instant::now() < patience, "the list never showed");
                assert!(!dialog.is_finished(), "the list closed by itself");
                std::thread::sleep(Duration::from_millis(50));
            };
            let mut text = vec![0u16; expected.len() + 16];
            // SAFETY: window belongs to this process and text is writable for its length.
            let length =
                unsafe { GetDlgItemTextW(window, ID_PATHS, text.as_mut_ptr(), text.len() as i32) };
            assert_eq!(String::from_utf16_lossy(&text[..length as usize]), expected);
            // SAFETY: the window stays open until its button is accepted.
            let disabled = || unsafe { IsWindowEnabled(GetDlgItem(window, IDOK)) } == 0;
            if button == IDOK && disabled() {
                // Too early: Delete is still disabled, so this does nothing.
                // SAFETY: a button press for a window of this process.
                let posted = unsafe { PostMessageW(window, WM_COMMAND, IDOK as usize, 0) };
                assert_ne!(posted, 0);
                while disabled() {
                    assert!(Instant::now() < patience, "Delete never became available");
                    assert!(!dialog.is_finished(), "an early press was taken");
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            // SAFETY: a button press for a window of this process.
            let posted = unsafe { PostMessageW(window, WM_COMMAND, button as usize, 0) };
            assert_ne!(posted, 0);
            dialog.join().unwrap()
        })
    }

    #[test]
    #[ignore = "opens a window on the GitHub-hosted runner"]
    fn hosted_list_window_shows_every_entry_and_obeys_its_buttons() {
        assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
        assert!(!press(3, IDCANCEL).unwrap());
        assert!(press(3, IDOK).unwrap());
        // As many entries as one run takes, far past the 32 KiB an edit field
        // holds by default.
        assert!(!press(4096, IDCANCEL).unwrap());
        assert!(matches!(
            native_confirm_dialog(&summary(1, Duration::from_secs(1)), &|| false),
            Err(HelperError::Consent(_))
        ));
        // Stop in the app, or an app that went away, closes an open list.
        assert!(!native_confirm_dialog(&summary(1, Duration::from_secs(60)), &|| true).unwrap());
    }
}
