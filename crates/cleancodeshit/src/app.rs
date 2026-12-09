//! Program entry: parse, gate by platform, set up the terminal, run.

use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use ccs_core::run::CancellationToken;

use crate::args::{self, CREDIT, Mode, Options, Parsed, UsageError};
use crate::console;
use crate::engine::CoreEngine;
use crate::flow::{self, Context, EXIT_FAILED, EXIT_OK, EXIT_USAGE};
use crate::input::StdinLines;
use crate::style::{self, ColorLevel, Detect, Style};
use crate::trust::{self, Trusted};
use crate::ui::Ui;
use crate::{refusal, scan_cmd};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Whether this build cleans on the operating system it runs on. Only Windows
/// has a verified live adapter. On macOS and Linux the Bash cleaner stays the
/// shipped tool and every run that would clean is refused.
pub const CLEAN_SUPPORTED: bool = cfg!(windows);

/// `argv` is the full argument list, program name first.
pub fn run(argv: Vec<OsString>) -> u8 {
    let mut argv = argv.into_iter();
    let program = argv.next();
    let prog = args::program_name(program.as_ref());
    match args::parse(argv) {
        Err(UsageError(message)) => {
            let _ = writeln!(io::stderr(), "{prog}: {message}");
            EXIT_USAGE
        }
        Ok(Parsed::Help) => {
            print_help(&prog);
            EXIT_OK
        }
        Ok(Parsed::Version) => {
            emit(&format!("cleancodeshit {VERSION}\n"));
            EXIT_OK
        }
        Ok(Parsed::Catalog) => catalog_summary(&prog),
        Ok(Parsed::Run(options)) => run_options(&prog, &options, CLEAN_SUPPORTED),
    }
}

/// Write to stdout and ignore a closed pipe, which `print!` would panic on.
fn emit(text: &str) {
    let mut out = io::stdout();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn print_help(prog: &str) {
    let stdout_is_terminal = io::stdout().is_terminal();
    let vt = console::enable_vt();
    let level = style::detect_color(&Detect {
        no_color_flag: false,
        stdout_is_terminal,
        vt_enabled: vt.enabled || (stdout_is_terminal && !vt.native_console),
        var: &env_var,
        native_console: vt.native_console,
    });
    let style = Style {
        level,
        ascii: style::detect_ascii(false, &env_var),
    };
    let mut text = args::usage(prog, VERSION);
    text.push_str(&format!("\n{}{CREDIT}{}\n", style.dim(), style.reset()));
    emit(&text);
}

fn catalog_summary(prog: &str) -> u8 {
    match ccs_core::Catalog::builtin() {
        Ok(catalog) => {
            emit(&format!(
                "schema version: {}\nitems: {}\nwindows entries: {}\n",
                catalog.schema_version,
                catalog.items.len(),
                catalog.windows.len()
            ));
            EXIT_OK
        }
        Err(error) => {
            let _ = writeln!(io::stderr(), "{prog}: invalid compiled-in catalog: {error}");
            EXIT_FAILED
        }
    }
}

/// Everything except `--help`, `--version` and `--catalog`.
fn run_options(prog: &str, options: &Options, clean_supported: bool) -> u8 {
    let cancel = CancellationToken::default();
    let run_id = run_id();
    if matches!(options.mode, Mode::Json | Mode::PlainScan) {
        // Read-only core diagnostics work everywhere.
        console::install_ctrl_handler(cancel.clone());
        let mut out = io::stdout();
        let mut err = io::stderr();
        return scan_cmd::run(
            &CoreEngine::new(),
            options.mode,
            prog,
            &run_id,
            &mut out,
            &mut err,
            &cancel,
        );
    }
    if !clean_supported {
        let _ = writeln!(io::stderr(), "{}", refusal::unsupported_system(prog));
        return EXIT_FAILED;
    }

    let vt = console::enable_vt();
    let stdout_is_terminal = io::stdout().is_terminal();
    let level = style::detect_color(&Detect {
        no_color_flag: options.no_color,
        stdout_is_terminal,
        vt_enabled: vt.enabled || (stdout_is_terminal && !vt.native_console),
        var: &env_var,
        native_console: vt.native_console,
    });
    let style = Style {
        level,
        ascii: style::detect_ascii(options.ascii, &env_var),
    };
    let handler_installed = console::install_ctrl_handler(cancel.clone());
    if !ctrl_handler_allows(options, handler_installed) {
        let _ = writeln!(io::stderr(), "{}", refusal::no_ctrl_handler(prog));
        return EXIT_FAILED;
    }
    // A bad entry in the trust list stops the run before anything is touched.
    let trusted = match resolve_trust(options) {
        Ok(trusted) => trusted,
        Err(message) => {
            let _ = writeln!(io::stderr(), "{prog}: {message}");
            return EXIT_USAGE;
        }
    };
    let mut out = io::stdout();
    let mut err = io::stderr();
    let ui = Ui::new(
        &mut out,
        &mut err,
        style,
        stdout_is_terminal,
        console::columns(),
    );
    console::set_animating(ui.animate && level != ColorLevel::Off);
    let mut input = StdinLines::new();
    let mut cx = Context {
        ui,
        input: &mut input,
        cancel,
        prog: prog.to_owned(),
        version: VERSION.to_owned(),
        stdin_is_terminal: io::stdin().is_terminal(),
        log_dir: console::local_app_data().map(|dir| dir.join("cleancodeshit").join("logs")),
        log_anchor: None,
        trusted,
        now: SystemTime::now(),
        run_id,
    };
    flow::run(&CoreEngine::new(), options, &mut cx)
}

/// The local accounts the person chose to trust, from the environment variable
/// and every `--trust-account`. Empty when they chose none.
fn resolve_trust(options: &Options) -> Result<Vec<Trusted>, String> {
    let entries = trust::entries(env_var(trust::ENV_VAR).as_deref(), &options.trust_accounts);
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    #[cfg(windows)]
    {
        trust::resolve(&entries, &crate::accounts::Accounts).map_err(|error| error.0)
    }
    #[cfg(not(windows))]
    {
        // Only Windows cleans, and the list matters only to a clean.
        Ok(Vec::new())
    }
}

/// Whether a run may go on when Windows refused the Ctrl+C handler. Without it
/// Ctrl+C would end the process in the middle of a removal, so only runs that
/// remove nothing are allowed: a dry run and the list.
fn ctrl_handler_allows(options: &Options, installed: bool) -> bool {
    installed || options.dry_run || options.mode == Mode::List
}

/// A unique id for this process's scan: letters, digits and hyphens.
fn run_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    format!("cli-{}-{millis}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_ids_are_plain_and_unique_per_process() {
        let id = run_id();
        assert!(id.starts_with("cli-"));
        assert!(
            id.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        );
    }

    #[test]
    fn a_system_without_a_verified_cleaner_refuses_before_touching_anything() {
        let options = Options {
            dry_run: true,
            ..Options::default()
        };
        // The refusal happens before an engine or terminal exists.
        assert_eq!(run_options("ccsh", &options, false), EXIT_FAILED);
        let list = Options {
            mode: Mode::List,
            ..Options::default()
        };
        assert_eq!(run_options("ccsh", &list, false), EXIT_FAILED);
    }

    #[test]
    fn a_refused_ctrl_c_handler_blocks_live_cleanup_only() {
        let live = Options::default();
        let dry = Options {
            dry_run: true,
            ..Options::default()
        };
        let list = Options {
            mode: Mode::List,
            ..Options::default()
        };
        assert!(!ctrl_handler_allows(&live, false));
        assert!(ctrl_handler_allows(&dry, false));
        assert!(ctrl_handler_allows(&list, false));
        assert!(ctrl_handler_allows(&live, true));
    }

    #[test]
    fn usage_errors_exit_2_and_help_and_version_exit_0() {
        let argv = |args: &[&str]| -> Vec<OsString> {
            std::iter::once("ccsh")
                .chain(args.iter().copied())
                .map(OsString::from)
                .collect()
        };
        assert_eq!(run(argv(&["--bogus"])), EXIT_USAGE);
        assert_eq!(run(argv(&["--select"])), EXIT_USAGE);
        assert_eq!(run(argv(&["--json", "--yes"])), EXIT_USAGE);
        assert_eq!(run(argv(&["--help"])), EXIT_OK);
        assert_eq!(run(argv(&["--version"])), EXIT_OK);
    }
}
