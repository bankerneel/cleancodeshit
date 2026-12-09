//! The hidden entry point the desktop app launches with UAC. It is not part
//! of the terminal cleaner, takes exactly one fixed argument shape and does
//! nothing else.

use std::ffi::OsString;
use std::process::ExitCode;

/// `elevated-delete --manifest <pipe> --sha256 <digest>`; `args` excludes the
/// leading `elevated-delete`.
pub fn run(args: &[OsString]) -> ExitCode {
    let [flag, path, digest_flag, digest] = args else {
        return invalid();
    };
    let Some(digest) = digest.to_str() else {
        return invalid();
    };
    if flag != "--manifest" || digest_flag != "--sha256" {
        return invalid();
    }
    match ccs_core::elevated_delete::run_helper(std::path::Path::new(path), digest) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cleancodeshit: elevated deletion refused or incomplete: {error}");
            ExitCode::from(1)
        }
    }
}

fn invalid() -> ExitCode {
    eprintln!("cleancodeshit: invalid elevated deletion arguments");
    ExitCode::from(2)
}
