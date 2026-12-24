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

#[cfg(test)]
mod tests {
    #[test]
    fn cli_help_keeps_elevated_delete_internal_only() {
        let text = crate::args::usage("cleancodeshit", "2.0.0");
        assert!(!text.contains("elevated-delete"), "{text}");
        #[cfg(windows)]
        {
            let err = ccs_core::elevated_delete::windows_helper_trust().unwrap_err();
            let msg = err.to_string();
            assert!(!msg.contains("cleancodeshit.exe"), "{msg}");
        }
    }
}
