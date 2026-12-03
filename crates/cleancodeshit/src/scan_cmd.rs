//! The read-only scan outputs: `--json` and the original `--scan` lines.

use std::io::{self, Write};

use ccs_core::run::{CancellationToken, Event, RunError};

use crate::args::Mode;
use crate::engine::Engine;
use crate::flow::{EXIT_FAILED, EXIT_INTERRUPTED, EXIT_OK};
use crate::refusal;

/// Scan and write one event per line. `Mode::Json` writes JSON and
/// `Mode::PlainScan` writes one plain line per scanned item. A closed pipe
/// stops the scan quietly.
pub fn run(
    engine: &dyn Engine,
    mode: Mode,
    prog: &str,
    run_id: &str,
    out: &mut dyn Write,
    err: &mut dyn Write,
    cancel: &CancellationToken,
) -> u8 {
    let json = mode == Mode::Json;
    let mut output_error: Option<io::Error> = None;
    let result = engine.scan(
        run_id,
        &mut |event| {
            if output_error.is_some() {
                return;
            }
            let written = if json {
                serde_json::to_vec(&event)
                    .map_err(io::Error::other)
                    .and_then(|line| out.write_all(&line))
                    .and_then(|()| writeln!(out))
                    .and_then(|()| out.flush())
            } else {
                plain_line(out, err, &event)
            };
            if let Err(error) = written {
                output_error = Some(error);
                cancel.cancel();
            }
        },
        cancel,
    );
    if let Some(error) = output_error {
        if error.kind() == io::ErrorKind::BrokenPipe {
            return EXIT_OK;
        }
        let _ = writeln!(err, "{prog}: could not write scan output: {error}");
        return EXIT_FAILED;
    }
    match result {
        Ok(_) => EXIT_OK,
        Err(RunError::Cancelled) => EXIT_INTERRUPTED,
        Err(RunError::Busy) => {
            let _ = writeln!(err, "{prog}: {}", refusal::busy(prog));
            EXIT_FAILED
        }
        Err(RunError::Refused(message)) => {
            if !json {
                // Plain mode already printed the core's error event.
                return EXIT_FAILED;
            }
            let _ = writeln!(err, "{prog}: {}", refusal::for_scan(prog, &message));
            EXIT_FAILED
        }
    }
}

fn plain_line(out: &mut dyn Write, err: &mut dyn Write, event: &Event) -> io::Result<()> {
    match event {
        Event::ItemDone {
            item_id,
            totals,
            status,
            detail,
            ..
        } => {
            write!(
                out,
                "{item_id}: {} bytes ({status:?})",
                totals.logical_bytes
            )?;
            if let Some(detail) = detail {
                write!(out, ": {}", crate::ui::sanitize(detail))?;
            }
            writeln!(out)
        }
        Event::Error { message, .. } => {
            let _ = writeln!(err, "cleancodeshit: {}", crate::ui::sanitize(message));
            Ok(())
        }
        _ => Ok(()),
    }
}
