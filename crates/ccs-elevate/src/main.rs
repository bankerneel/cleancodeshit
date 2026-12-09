//! Scoped elevation helper binary (`ccs-elevate.exe`).
//!
//! Invoked only via UAC (`ShellExecuteExW` verb `"runas"`) from the desktop
//! application's install directory to remove needs-admin cache entries verified
//! against sealed scan consent.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
#![deny(unsafe_code)]

#[cfg(all(feature = "ci-autoconfirm", not(debug_assertions)))]
compile_error!("`ci-autoconfirm` feature must never be compiled into release builds");

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Eq, PartialEq)]
struct ParsedArgs {
    manifest: PathBuf,
    sha256: String,
}

fn parse_args<I>(args: I) -> Result<ParsedArgs, &'static str>
where
    I: IntoIterator<Item = OsString>,
{
    let mut iter = args.into_iter().skip(1);
    let Some(subcommand) = iter.next() else {
        return Err("missing subcommand");
    };
    if subcommand != "elevated-delete" {
        return Err("unrecognized subcommand");
    }
    let (Some(manifest_flag), Some(manifest), Some(digest_flag), Some(digest), None) = (
        iter.next(),
        iter.next(),
        iter.next(),
        iter.next().and_then(|value| value.into_string().ok()),
        iter.next(),
    ) else {
        return Err("invalid elevated deletion arguments");
    };
    if manifest_flag != "--manifest" || digest_flag != "--sha256" || digest.is_empty() {
        return Err("invalid elevated deletion arguments");
    }
    Ok(ParsedArgs {
        manifest: PathBuf::from(manifest),
        sha256: digest,
    })
}

fn main() -> ExitCode {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
        };
        // SAFETY: LOAD_LIBRARY_SEARCH_SYSTEM32 is a constant bitmask; restricting
        // DLL search before any runtime work blocks side-loading outside System32.
        #[allow(unsafe_code)]
        let ok = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if ok == 0 {
            return ExitCode::from(2);
        }
    }
    let parsed = match parse_args(std::env::args_os()) {
        Ok(args) => args,
        Err(reason) => {
            eprintln!("ccs-elevate: {reason}");
            return ExitCode::from(2);
        }
    };
    match ccs_core::elevated_delete::run_helper(&parsed.manifest, &parsed.sha256) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ccs-elevate: elevated deletion refused or incomplete: {error}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_accepts_exact_elevated_delete_invocation() {
        let parsed = parse_args([
            OsString::from("ccs-elevate.exe"),
            OsString::from("elevated-delete"),
            OsString::from("--manifest"),
            OsString::from(r"\\.\pipe\ccs-elevated-abc-0102.json"),
            OsString::from("--sha256"),
            OsString::from("0123456789abcdef"),
        ])
        .unwrap();
        assert_eq!(
            parsed,
            ParsedArgs {
                manifest: PathBuf::from(r"\\.\pipe\ccs-elevated-abc-0102.json"),
                sha256: "0123456789abcdef".to_owned(),
            }
        );
    }

    #[test]
    fn parse_args_refuses_missing_extra_or_wrong_flags() {
        assert!(parse_args([OsString::from("ccs-elevate.exe")]).is_err());
        assert!(parse_args([OsString::from("ccs-elevate.exe"), OsString::from("--scan")]).is_err());
        assert!(
            parse_args([
                OsString::from("ccs-elevate.exe"),
                OsString::from("elevated-delete"),
                OsString::from("--manifest"),
                OsString::from("pipe"),
                OsString::from("--sha256"),
                OsString::from(""),
            ])
            .is_err()
        );
        assert!(
            parse_args([
                OsString::from("ccs-elevate.exe"),
                OsString::from("elevated-delete"),
                OsString::from("--manifest"),
                OsString::from("pipe"),
                OsString::from("--sha256"),
                OsString::from("abcd"),
                OsString::from("extra"),
            ])
            .is_err()
        );
    }
}
