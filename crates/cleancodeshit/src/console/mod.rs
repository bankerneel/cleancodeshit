//! The operating system's console: virtual terminal mode, width, Ctrl+C and
//! the known folder the run log lives in.
//!
//! Windows needs a few native calls for these. They live in one small module
//! with a safety note on each, so the rest of the crate stays safe code.

use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;
#[cfg(windows)]
use windows as imp;

#[cfg(not(windows))]
mod other;
#[cfg(not(windows))]
use other as imp;

pub use imp::{columns, enable_vt, install_ctrl_handler, local_app_data};

/// Set while a spinner is drawn, so a forced exit can show the cursor again.
static ANIMATING: AtomicBool = AtomicBool::new(false);

pub fn set_animating(on: bool) {
    ANIMATING.store(on, Ordering::SeqCst);
}

#[cfg_attr(not(windows), allow(dead_code))]
fn animating() -> bool {
    ANIMATING.load(Ordering::SeqCst)
}
