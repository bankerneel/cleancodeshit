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

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, DS_CENTER, DS_MODALFRAME, DS_SETFONT, DialogBoxIndirectParamW,
    ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, EndDialog, GWLP_USERDATA,
    GetWindowLongPtrW, IDCANCEL, IDOK, KillTimer, SendDlgItemMessageW, SetDlgItemTextW, SetTimer,
    SetWindowLongPtrW, WM_CLOSE, WM_COMMAND, WM_INITDIALOG, WM_TIMER, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_EX_TOPMOST, WS_HSCROLL, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::elevated_delete::{HelperError, HelperResult};

const ID_HEADER: i32 = 100;
const ID_PATHS: i32 = 101;
const ID_FOOTER: i32 = 102;
const TIMER_DEADLINE: usize = 1;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const SS_LEFT_STYLE: u32 = 0x0000_0000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ConfirmationSummary {
    pub requester: String,
    pub entry_count: usize,
    pub total_bytes: u64,
    pub all_paths: Vec<String>,
    pub remaining_secs: u64,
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

struct DialogState {
    header: Vec<u16>,
    paths: Vec<u16>,
    footer: Vec<u16>,
    deadline_ms: u32,
    expired: Cell<bool>,
}

unsafe extern "system" fn confirm_dialog_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match msg {
        WM_INITDIALOG => {
            // SAFETY: lparam was passed cleanly from DialogBoxIndirectParamW for this modal call.
            let state = unsafe { &*(lparam as *const DialogState) };
            // SAFETY: storing pointer cleanly in hwnd GWLP_USERDATA while modal dialog runs.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam) };
            // SAFETY: dialog controls and NUL-terminated UTF-16 strings stay live for call duration.
            unsafe {
                SetDlgItemTextW(hwnd, ID_HEADER, state.header.as_ptr());
                SendDlgItemMessageW(hwnd, ID_PATHS, EM_SETLIMITTEXT, 0, 0);
                SetDlgItemTextW(hwnd, ID_PATHS, state.paths.as_ptr());
                SetDlgItemTextW(hwnd, ID_FOOTER, state.footer.as_ptr());
                SetTimer(hwnd, TIMER_DEADLINE, state.deadline_ms.max(1), None);
            }
            1
        }
        WM_TIMER if wparam == TIMER_DEADLINE => {
            // SAFETY: GWLP_USERDATA holds our live DialogState pointer if initialized.
            let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            if raw != 0 {
                // SAFETY: DialogState outlives the modal dialog loop.
                let state = unsafe { &*(raw as *const DialogState) };
                state.expired.set(true);
            }
            // SAFETY: hwnd is a live modal dialog handle.
            unsafe {
                KillTimer(hwnd, TIMER_DEADLINE);
                EndDialog(hwnd, IDCANCEL as isize);
            }
            1
        }
        WM_COMMAND => {
            let control_id = (wparam & 0xFFFF) as i32;
            if control_id == IDOK || control_id == IDCANCEL {
                // SAFETY: hwnd is a live modal dialog handle.
                unsafe {
                    KillTimer(hwnd, TIMER_DEADLINE);
                    EndDialog(hwnd, control_id as isize);
                }
                1
            } else {
                0
            }
        }
        WM_CLOSE => {
            // SAFETY: hwnd is a live modal dialog handle.
            unsafe {
                KillTimer(hwnd, TIMER_DEADLINE);
                EndDialog(hwnd, IDCANCEL as isize);
            }
            1
        }
        _ => 0,
    }
}

pub(super) fn native_confirm_dialog(summary: &ConfirmationSummary) -> HelperResult<bool> {
    if summary.remaining_secs == 0 {
        return Err(HelperError::Consent(
            "the consent record has expired; scan again",
        ));
    }
    let template = DialogTemplateBuilder::build_confirmation_template();
    let deadline_ms = summary
        .remaining_secs
        .saturating_mul(1000)
        .min(i32::MAX as u64) as u32;
    let state = DialogState {
        header: wide_nul(&format_confirmation_header(summary)),
        paths: wide_nul(&format_confirmation_paths(summary)),
        footer: wide_nul(&format_confirmation_footer(summary)),
        deadline_ms,
        expired: Cell::new(false),
    };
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
    if state.expired.get() {
        return Err(HelperError::Consent(
            "the consent record has expired; scan again",
        ));
    }
    if choice <= 0 {
        return Err(HelperError::Refused(
            "the Windows administrator confirmation dialog could not be shown",
        ));
    }
    Ok(choice == IDOK as isize)
}

#[cfg(all(feature = "ci-autoconfirm", debug_assertions))]
pub(super) fn default_confirmer(summary: &ConfirmationSummary) -> HelperResult<bool> {
    if summary.remaining_secs == 0 {
        return Err(HelperError::Consent(
            "the consent record has expired; scan again",
        ));
    }
    // Compile-time feature-gated fixture marker checked missing in release builds.
    let _marker = std::hint::black_box("CCS_CI_AUTOCONFIRM_ACTIVE_MARKER");
    Ok(true)
}

#[cfg(not(all(feature = "ci-autoconfirm", debug_assertions)))]
pub(super) fn default_confirmer(summary: &ConfirmationSummary) -> HelperResult<bool> {
    native_confirm_dialog(summary)
}
