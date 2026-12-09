//! Clean Code Shit 2.0 command line cleaner.
//!
//! On Windows it scans, shows what each item uses, asks, cleans through the
//! shared core and reports. On macOS and Linux the Bash cleaner stays the
//! shipped tool and this binary only offers the read-only scan outputs.

#![deny(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

#[cfg(windows)]
#[allow(unsafe_code)]
mod accounts;
mod app;
mod args;
mod console;
mod elevated;
mod engine;
mod flow;
mod input;
mod log;
mod model;
#[cfg(windows)]
#[allow(unsafe_code)]
mod private_dir;
mod refusal;
mod report;
mod scan_cmd;
mod select;
mod style;
mod trust;
mod ui;
mod view;

use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    let argv: Vec<OsString> = std::env::args_os().collect();
    if argv.get(1).is_some_and(|arg| arg == "elevated-delete") {
        return elevated::run(&argv[2..]);
    }
    ExitCode::from(app::run(argv))
}
