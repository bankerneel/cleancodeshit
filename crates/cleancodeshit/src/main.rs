//! Preview CLI for Clean Code Shit 2.0.

#![forbid(unsafe_code)]

use std::io::{self, Write};

use ccs_core::run::{CancellationToken, Event, ScanRequest, scan};

const HELP: &str = "\
cleancodeshit 2.0 preview

Usage: cleancodeshit [OPTION]

Options:
  -h, --help        Show this help and exit
  -V, --version     Show the version and exit
      --catalog     Show compiled-in catalog summary and exit
      --scan        Scan catalog paths using the shared core
      --json        Scan and stream one JSON event per line

Pass --scan --json to request the same JSON scan stream explicitly.
Preview scanning is read only.
";

fn main() {
    let mut args = std::env::args_os().skip(1);
    let Some(option) = args.next() else {
        print!("{HELP}");
        return;
    };

    match option.to_str() {
        Some("-h" | "--help") => print!("{HELP}"),
        Some("-V" | "--version") => println!("cleancodeshit {}", env!("CARGO_PKG_VERSION")),
        Some("--catalog") => catalog_summary(),
        Some("--scan") => match (args.next(), args.next()) {
            (None, None) => scan_catalog(false),
            (Some(format), None) if format == "--json" => scan_catalog(true),
            _ => invalid_scan_options(),
        },
        Some("--json") => {
            if args.next().is_some() {
                invalid_scan_options();
            }
            scan_catalog(true);
        }
        Some("elevated-delete") => {
            let (Some(flag), Some(path), Some(digest_flag), Some(digest), None) = (
                args.next(),
                args.next(),
                args.next(),
                args.next(),
                args.next(),
            ) else {
                eprintln!("cleancodeshit: invalid elevated deletion arguments");
                std::process::exit(2);
            };
            if flag != "--manifest" || digest_flag != "--sha256" {
                eprintln!("cleancodeshit: invalid elevated deletion arguments");
                std::process::exit(2);
            }
            if let Err(error) = ccs_core::elevated_delete::run_helper(
                std::path::Path::new(&path),
                digest.to_str().unwrap_or_default(),
            ) {
                eprintln!("cleancodeshit: elevated deletion refused or incomplete: {error}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!(
                "cleancodeshit: unrecognized option `{}`\n",
                option.to_string_lossy()
            );
            print!("{HELP}");
            std::process::exit(2);
        }
    }
}

fn invalid_scan_options() -> ! {
    eprintln!("cleancodeshit: expected --scan [--json] or --json");
    std::process::exit(2);
}

fn scan_catalog(json: bool) {
    let request = ScanRequest {
        run_id: "cli-scan".to_owned(),
        item_ids: Vec::new(),
        workers: None,
    };
    let cancel = CancellationToken::default();
    let mut stdout = io::stdout().lock();
    let mut output_error = None;
    let result = scan(
        request,
        &mut |event| {
            if output_error.is_some() {
                return;
            }
            let result = if json {
                serde_json::to_vec(&event)
                    .map_err(io::Error::other)
                    .and_then(|line| stdout.write_all(&line))
                    .and_then(|()| writeln!(stdout))
                    .and_then(|()| stdout.flush())
            } else {
                print_scan_event(&mut stdout, event)
            };
            if let Err(error) = result {
                output_error = Some(error);
                cancel.cancel();
            }
        },
        &cancel,
    );
    if let Some(error) = output_error {
        if error.kind() != io::ErrorKind::BrokenPipe {
            eprintln!("cleancodeshit: could not write scan output: {error}");
            std::process::exit(1);
        }
    } else if result.is_err() {
        std::process::exit(1);
    }
}

fn print_scan_event(output: &mut impl Write, event: Event) -> io::Result<()> {
    match event {
        Event::ItemDone {
            item_id,
            totals,
            status,
            detail,
            ..
        } => {
            write!(
                output,
                "{item_id}: {} bytes ({status:?})",
                totals.logical_bytes
            )?;
            if let Some(detail) = detail {
                write!(output, ": {detail}")?;
            }
            writeln!(output)
        }
        Event::Error { message, .. } => {
            eprintln!("cleancodeshit: {message}");
            Ok(())
        }
        _ => Ok(()),
    }
}

fn catalog_summary() {
    match ccs_core::Catalog::builtin() {
        Ok(catalog) => {
            println!("schema version: {}", catalog.schema_version);
            println!("items: {}", catalog.items.len());
            println!("windows entries: {}", catalog.windows.len());
        }
        Err(error) => {
            eprintln!("cleancodeshit: invalid compiled-in catalog: {error}");
            std::process::exit(1);
        }
    }
}
