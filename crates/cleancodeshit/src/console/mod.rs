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

/// Set while items are being removed. A further Ctrl+C then keeps asking the
/// run to stop at the next safe point and never ends the process, so the
/// partial summary is always printed.
static DELETING: AtomicBool = AtomicBool::new(false);

pub fn set_animating(on: bool) {
    ANIMATING.store(on, Ordering::SeqCst);
}

#[cfg_attr(not(windows), allow(dead_code))]
fn animating() -> bool {
    ANIMATING.load(Ordering::SeqCst)
}

/// Marks removal as active until it is dropped, including on a panic.
pub struct Deleting(());

impl Deleting {
    pub fn begin() -> Self {
        DELETING.store(true, Ordering::SeqCst);
        #[cfg(test)]
        DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self(())
    }
}

impl Drop for Deleting {
    fn drop(&mut self) {
        DELETING.store(false, Ordering::SeqCst);
        #[cfg(test)]
        DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

#[cfg(test)]
thread_local! {
    /// How many removal guards this test thread holds. The flag above is shared
    /// by every test, so tests read this instead.
    static DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// How many removal guards the current test thread holds.
#[cfg(test)]
pub fn deleting_depth() -> u32 {
    DEPTH.with(std::cell::Cell::get)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn deleting() -> bool {
    DELETING.load(Ordering::SeqCst)
}

/// What one Ctrl+C, Ctrl+Break or console close does.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
enum Press {
    /// Ask the run to stop at the next safe point.
    Cancel,
    /// End the process now. Only a stuck scan or prompt can need this.
    ForceExit,
}

/// `earlier` is how many presses came before this one. While items are being
/// removed every press only asks again, so the run always ends on its own and
/// prints what it did.
#[cfg_attr(not(windows), allow(dead_code))]
fn press_action(earlier: u32, deleting: bool) -> Press {
    if earlier >= 1 && !deleting {
        Press::ForceExit
    } else {
        Press::Cancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_press_asks_the_run_to_stop() {
        assert_eq!(press_action(0, false), Press::Cancel);
        assert_eq!(press_action(0, true), Press::Cancel);
    }

    #[test]
    fn a_second_press_ends_a_stuck_scan_or_prompt() {
        assert_eq!(press_action(1, false), Press::ForceExit);
        assert_eq!(press_action(7, false), Press::ForceExit);
    }

    #[test]
    fn no_press_ends_the_process_while_items_are_being_removed() {
        for earlier in [1, 2, 10, u32::MAX] {
            assert_eq!(press_action(earlier, true), Press::Cancel, "{earlier}");
        }
    }
}
