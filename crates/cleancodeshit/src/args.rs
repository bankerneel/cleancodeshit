//! Command line parsing.
//!
//! The grammar follows the Bash cleaner: long and short flags, `--select`
//! with a separate or `=` value, and no combined short flags. Parsing never
//! touches the machine. Every problem is a [`UsageError`] and ends in exit 2.

use std::ffi::OsString;

/// The credit line the Bash cleaner shows under its banner.
pub const CREDIT: &str = "Created by Neel Banker, based on real-life usage.";

/// What the run does with the scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Scan, review, choose, confirm, clean and report.
    Interactive,
    /// Scan and show the review table, then stop.
    List,
    /// Scan and stream one JSON event per line.
    Json,
    /// The original preview output: one plain line per scanned item.
    PlainScan,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    pub dry_run: bool,
    pub yes: bool,
    pub select: Option<String>,
    pub no_color: bool,
    pub ascii: bool,
    /// Local accounts or groups to trust, from every `--trust-account`.
    pub trust_accounts: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            mode: Mode::Interactive,
            dry_run: false,
            yes: false,
            select: None,
            no_color: false,
            ascii: false,
            trust_accounts: Vec::new(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Help,
    Version,
    Catalog,
    Run(Options),
}

/// A problem with the arguments. The text has no program name prefix.
#[derive(Debug, PartialEq, Eq)]
pub struct UsageError(pub String);

pub fn parse<I>(args: I) -> Result<Parsed, UsageError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut options = Options::default();
    let mut json = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let Some(text) = arg.to_str() else {
            return Err(unknown(&arg.to_string_lossy()));
        };
        match text {
            "-h" | "--help" => return Ok(Parsed::Help),
            "-V" | "--version" => return Ok(Parsed::Version),
            "--catalog" => return Ok(Parsed::Catalog),
            "-l" | "--list" => options.mode = Mode::List,
            "-n" | "--dry-run" => options.dry_run = true,
            "-y" | "--yes" => options.yes = true,
            "--no-color" => options.no_color = true,
            "--ascii" => options.ascii = true,
            "--json" => json = true,
            "--scan" => options.mode = Mode::PlainScan,
            "-s" | "--select" => {
                let value = args
                    .next()
                    .ok_or_else(|| UsageError("--select needs a value".to_owned()))?;
                options.select = Some(select_value(&value)?);
            }
            "--trust-account" => {
                let value = args
                    .next()
                    .ok_or_else(|| UsageError("--trust-account needs a value".to_owned()))?;
                options.trust_accounts.push(trust_value(&value)?);
            }
            _ => {
                if let Some(value) = text.strip_prefix("--select=") {
                    options.select = Some(select_value(&OsString::from(value))?);
                } else if let Some(value) = text.strip_prefix("--trust-account=") {
                    options
                        .trust_accounts
                        .push(trust_value(&OsString::from(value))?);
                } else {
                    return Err(unknown(text));
                }
            }
        }
    }
    if json {
        if options.select.is_some() || options.yes || options.dry_run {
            return Err(UsageError(
                "--json only scans; it cannot be combined with --select, --yes or --dry-run"
                    .to_owned(),
            ));
        }
        options.mode = Mode::Json;
    }
    Ok(Parsed::Run(options))
}

fn select_value(value: &OsString) -> Result<String, UsageError> {
    let Some(text) = value.to_str() else {
        return Err(UsageError("--select needs a plain text value".to_owned()));
    };
    if text.trim().is_empty() {
        return Err(UsageError("--select needs a non-empty value".to_owned()));
    }
    Ok(text.to_owned())
}

fn trust_value(value: &OsString) -> Result<String, UsageError> {
    let Some(text) = value.to_str() else {
        return Err(UsageError(
            "--trust-account needs a plain text value".to_owned(),
        ));
    };
    if text.trim().is_empty() {
        return Err(UsageError(
            "--trust-account needs a non-empty value".to_owned(),
        ));
    }
    Ok(text.to_owned())
}

fn unknown(option: &str) -> UsageError {
    UsageError(format!("unknown option '{option}' (try --help)"))
}

/// The name this program was started as, for help and usage text. It is the
/// file stem of the first argument, so `ccsh.exe` shows `ccsh`. Anything
/// unusual falls back to `cleancodeshit`.
pub fn program_name(argv0: Option<&OsString>) -> String {
    const FALLBACK: &str = "cleancodeshit";
    let Some(argv0) = argv0 else {
        return FALLBACK.to_owned();
    };
    // Split on both separators, so the result does not depend on the platform
    // the program was started from, and drop one trailing `.exe`.
    let text = argv0.to_string_lossy();
    let name = text.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = match name.rsplit_once('.') {
        Some((stem, extension)) if extension.eq_ignore_ascii_case("exe") => stem,
        _ => name,
    }
    .to_owned();
    let plain = !stem.is_empty()
        && stem.len() <= 32
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if plain { stem } else { FALLBACK.to_owned() }
}

/// The help text. `prog` is the invoked name.
pub fn usage(prog: &str, version: &str) -> String {
    format!(
        "\
{prog} {version}: free disk space used by developer tool caches (Windows preview).

Usage:
  {prog}                       scan, choose, confirm, clean, report
  {prog} --list                scan and show usage only; change nothing
  {prog} --dry-run             go through the whole flow but run nothing
  {prog} --select ITEMS        preselect items and skip the picker
  {prog} --select ITEMS --yes  clean without any prompt (safe and caution items only)
  {prog} --json                scan and print one JSON event per line

ITEMS is a list of numbers, ranges, item names or presets, separated by
spaces or commas, for example \"1 3 5-7\", \"bun,cargo\" or \"safe\".
  safe   every item marked safe that this build can clean
  all    every safe and caution item that this build can clean

Options:
  -l, --list        show usage and exit
  -n, --dry-run     show what would run; change nothing
  -s, --select L    preselect items (see above)
  -y, --yes         do not ask for confirmation (refuses danger items)
      --json        scan only and stream one JSON event per line
      --no-color    plain output (also honoured: NO_COLOR=1)
      --ascii       ASCII symbols only (also CLEANCODESHIT_ASCII=1)
      --trust-account NAME
                    trust a local account or group (a name such as
                    MACHINE\\Group, or a SID) like yourself when checking the
                    folders of the run log; repeat it for more. Also
                    CLEANCODESHIT_TRUSTED_ACCOUNTS, separated by semicolons.
                    Broad groups and domain accounts are refused.
  -h, --help        this help
  -V, --version     print the version

Risk levels:
  safe     a cache the tool rebuilds or re-downloads on demand
  caution  re-download is slow or large, or it removes old versions
  danger   can lose data; needs \"yes\" typed in full, never in a preset

Items this preview cannot clean yet are listed with the reason. Entries that
Windows denies access to are reported as needing admin and left in place. This
version never asks for administrator rights and refuses to run elevated.

Exit codes:
  0    success: a list, a dry run, a quit, or every selected item cleaned
  1    failure or refusal: an item failed or needs admin, another cleanup is
       running, the scan is too old, or this system is not supported
  2    invalid input: a bad option or selection, --yes with danger items, or
       no terminal to ask on
  130  interrupted with Ctrl+C
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(args: &[&str]) -> Result<Parsed, UsageError> {
        parse(args.iter().map(OsString::from))
    }

    fn run(args: &[&str]) -> Options {
        match parse_all(args) {
            Ok(Parsed::Run(options)) => options,
            other => panic!("expected a run, got {other:?}"),
        }
    }

    fn error(args: &[&str]) -> String {
        match parse_all(args) {
            Err(UsageError(message)) => message,
            other => panic!("expected a usage error, got {other:?}"),
        }
    }

    #[test]
    fn no_arguments_start_the_interactive_flow() {
        assert_eq!(run(&[]), Options::default());
    }

    #[test]
    fn every_flag_has_a_short_and_a_long_form_where_the_bash_cli_does() {
        assert_eq!(run(&["-l"]).mode, Mode::List);
        assert_eq!(run(&["--list"]).mode, Mode::List);
        assert!(run(&["-n"]).dry_run);
        assert!(run(&["--dry-run"]).dry_run);
        assert!(run(&["-y"]).yes);
        assert!(run(&["--yes"]).yes);
        assert!(run(&["--no-color"]).no_color);
        assert!(run(&["--ascii"]).ascii);
        assert_eq!(parse_all(&["-h"]), Ok(Parsed::Help));
        assert_eq!(parse_all(&["--help"]), Ok(Parsed::Help));
        assert_eq!(parse_all(&["-V"]), Ok(Parsed::Version));
        assert_eq!(parse_all(&["--version"]), Ok(Parsed::Version));
        assert_eq!(parse_all(&["--catalog"]), Ok(Parsed::Catalog));
    }

    #[test]
    fn select_takes_a_separate_or_attached_value() {
        assert_eq!(run(&["--select", "safe"]).select.as_deref(), Some("safe"));
        assert_eq!(run(&["-s", "1 3 5-7"]).select.as_deref(), Some("1 3 5-7"));
        assert_eq!(
            run(&["--select=bun,cargo"]).select.as_deref(),
            Some("bun,cargo")
        );
        // A later value replaces an earlier one, as in the Bash cleaner.
        assert_eq!(run(&["-s", "a", "-s", "b"]).select.as_deref(), Some("b"));
    }

    #[test]
    fn select_needs_a_non_empty_value() {
        assert_eq!(error(&["--select"]), "--select needs a value");
        assert_eq!(error(&["-s"]), "--select needs a value");
        assert_eq!(error(&["--select", ""]), "--select needs a non-empty value");
        assert_eq!(error(&["--select=  "]), "--select needs a non-empty value");
    }

    #[test]
    fn trust_account_can_repeat_and_takes_a_separate_or_attached_value() {
        let options = run(&[
            "--trust-account",
            "BOX\\Agents",
            "--trust-account=S-1-5-21-1-2-3-1007",
        ]);
        assert_eq!(
            options.trust_accounts,
            ["BOX\\Agents", "S-1-5-21-1-2-3-1007"]
        );
        assert!(run(&[]).trust_accounts.is_empty());
        assert_eq!(error(&["--trust-account"]), "--trust-account needs a value");
        assert_eq!(
            error(&["--trust-account", "  "]),
            "--trust-account needs a non-empty value"
        );
        assert_eq!(
            error(&["--trust-account="]),
            "--trust-account needs a non-empty value"
        );
    }

    #[test]
    fn combined_short_flags_positionals_and_unknown_options_are_refused() {
        assert_eq!(error(&["-ny"]), "unknown option '-ny' (try --help)");
        assert_eq!(error(&["bun"]), "unknown option 'bun' (try --help)");
        assert_eq!(error(&["--force"]), "unknown option '--force' (try --help)");
    }

    #[test]
    fn json_only_scans_and_cannot_clean() {
        assert_eq!(run(&["--json"]).mode, Mode::Json);
        assert_eq!(run(&["--scan", "--json"]).mode, Mode::Json);
        assert_eq!(run(&["--list", "--json"]).mode, Mode::Json);
        assert_eq!(run(&["--scan"]).mode, Mode::PlainScan);
        for conflict in [
            &["--json", "--select", "safe"][..],
            &["--json", "--yes"],
            &["--dry-run", "--json"],
        ] {
            assert!(error(conflict).starts_with("--json only scans"));
        }
    }

    #[test]
    fn help_and_version_win_at_the_position_they_appear() {
        assert_eq!(parse_all(&["--bogus", "--help"]), Err(unknown("--bogus")));
        assert_eq!(parse_all(&["--help", "--bogus"]), Ok(Parsed::Help));
    }

    #[test]
    fn program_name_comes_from_the_invoked_file_stem() {
        let name = |arg: &str| program_name(Some(&OsString::from(arg)));
        assert_eq!(name(r"C:\Users\x\bin\ccsh.exe"), "ccsh");
        assert_eq!(name("CCSH.EXE"), "CCSH");
        assert_eq!(name("cleancodeshit"), "cleancodeshit");
        assert_eq!(name("bin/cleancodeshit.exe"), "cleancodeshit");
        assert_eq!(program_name(None), "cleancodeshit");
        assert_eq!(name(""), "cleancodeshit");
        assert_eq!(name("odd name.exe"), "cleancodeshit");
        assert_eq!(name(&format!("{}.exe", "x".repeat(40))), "cleancodeshit");
    }

    #[test]
    fn usage_shows_the_invoked_name_everywhere_and_documents_exit_codes() {
        let text = usage("ccsh", "2.0.0-alpha.1");
        assert!(text.starts_with("ccsh 2.0.0-alpha.1:"));
        assert!(text.contains("  ccsh --list "));
        assert!(text.contains("  ccsh --select ITEMS --yes "));
        assert!(text.contains("--trust-account NAME"));
        assert!(text.contains("CLEANCODESHIT_TRUSTED_ACCOUNTS"));
        assert!(!text.contains("cleancodeshit --"), "{text}");
        for code in ["  0 ", "  1 ", "  2 ", "  130 "] {
            assert!(text.contains(code), "{code}");
        }
        assert!(text.is_ascii());
        assert!(!text.contains('\u{2013}') && !text.contains('\u{2014}'));
    }
}
