use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ccs_core::run::{
    CancellationToken, Event, EventSink, ScanOptions, ScanRequest, scan_with_options,
};
use serde::Serialize;
use tauri::{State, ipc::Channel};

use crate::PreviewMode;
use crate::clean::SealedScans;

const MAX_BATCH: usize = 16;
const BATCH_INTERVAL: Duration = Duration::from_millis(32);
const IDLE_INTERVAL: Duration = Duration::from_secs(1);
const RECEIPT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub(crate) struct ScanRuns(Arc<Mutex<Option<ActiveRun>>>);

struct ActiveRun {
    id: String,
    cancel: CancellationToken,
    receipt: Option<(u32, SyncSender<()>)>,
}

pub(crate) struct RunLease {
    runs: ScanRuns,
    id: String,
    cancel: CancellationToken,
}

impl ScanRuns {
    pub(crate) fn begin(&self, id: String) -> Result<RunLease, ScanError> {
        if id.is_empty()
            || id.len() > 96
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(ScanError::InvalidRunId);
        }
        let mut active = self.0.lock().map_err(|_| ScanError::WorkerFailed)?;
        if active.is_some() {
            return Err(ScanError::ScanBusy);
        }
        let cancel = CancellationToken::default();
        *active = Some(ActiveRun {
            id: id.clone(),
            cancel: cancel.clone(),
            receipt: None,
        });
        Ok(RunLease {
            runs: self.clone(),
            id,
            cancel,
        })
    }

    fn cancel(&self, id: Option<&str>) {
        if let Ok(active) = self.0.lock()
            && let Some(run) = active
                .as_ref()
                .filter(|run| id.is_none_or(|id| id == run.id))
        {
            run.cancel.cancel();
        }
    }

    pub(crate) fn cancel_active(&self) {
        self.cancel(None);
    }

    fn acknowledge(&self, id: &str, sequence: u32) {
        if let Ok(mut active) = self.0.lock()
            && let Some(run) = active.as_mut().filter(|run| run.id == id)
            && run
                .receipt
                .as_ref()
                .is_some_and(|(pending, _)| *pending == sequence)
            && let Some((_, sender)) = run.receipt.take()
        {
            let _ = sender.try_send(());
        }
    }
}

impl RunLease {
    fn deliver(
        &self,
        sequence: u32,
        events: Vec<Event>,
        send: &mut impl FnMut(ScanBatch) -> Result<(), ScanError>,
        timeout: Duration,
    ) -> Result<(), ScanError> {
        let (sender, receiver) = mpsc::sync_channel(1);
        {
            let mut active = self.runs.0.lock().map_err(|_| ScanError::WorkerFailed)?;
            let run = active
                .as_mut()
                .filter(|run| run.id == self.id)
                .ok_or(ScanError::WorkerFailed)?;
            run.receipt = Some((sequence, sender));
        }
        // A webview can disappear after Tauri accepts a send. One receipt
        // per batch bounds in-flight traffic and detects a closed receiver.
        send(ScanBatch { sequence, events })?;
        receiver
            .recv_timeout(timeout)
            .map_err(|_| ScanError::ReceiverClosed)
    }
}

impl Drop for RunLease {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Ok(mut active) = self.runs.0.lock()
            && active.as_ref().is_some_and(|run| run.id == self.id)
        {
            *active = None;
        }
    }
}

#[derive(Serialize)]
pub(crate) struct ScanBatch {
    sequence: u32,
    events: Vec<Event>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ScanError {
    /// A project search named something that is not a folder below the home.
    InvalidFolder,
    InvalidRunId,
    LiveScanDisabled,
    /// The scan a project search adds to is gone, too old or being cleaned.
    NoScan,
    ReceiverClosed,
    ScanBusy,
    WorkerFailed,
}

#[tauri::command]
pub(crate) async fn start_scan(
    mode: State<'_, PreviewMode>,
    runs: State<'_, ScanRuns>,
    scans: State<'_, SealedScans>,
    run_id: String,
    events: Channel<ScanBatch>,
) -> Result<(), ScanError> {
    if *mode.inner() != PreviewMode::Live {
        return Err(ScanError::LiveScanDisabled);
    }
    let lease = runs.begin(run_id)?;
    // A new scan retires the old one, so cleanup can only run from the scan
    // the user is looking at.
    let scans = scans.inner().clone();
    scans.clear();
    tauri::async_runtime::spawn_blocking(move || {
        let request = ScanRequest {
            run_id: lease.id.clone(),
            item_ids: Vec::new(),
            workers: None,
        };
        let mut sealed = None;
        let streamed = stream_scan(
            &lease,
            |events, cancel| {
                // Child folder names only ever reach this window's space
                // map. The desktop does not log scan events.
                let options = ScanOptions { child_sizes: true };
                sealed = scan_with_options(request, options, events, cancel).ok();
            },
            |batch| events.send(batch).map_err(|_| ScanError::ReceiverClosed),
        );
        // Stored before this command resolves, so the window can ask for the
        // cleanup plan as soon as the scan call returns.
        if streamed.is_ok()
            && let Some(snapshot) = sealed
        {
            scans.store(snapshot);
        }
        streamed
    })
    .await
    .map_err(|_| ScanError::WorkerFailed)?
}

#[tauri::command]
pub(crate) fn cancel_scan(runs: State<'_, ScanRuns>, run_id: String) {
    runs.cancel(Some(&run_id));
}

#[tauri::command]
pub(crate) fn ack_scan_batch(runs: State<'_, ScanRuns>, run_id: String, sequence: u32) {
    runs.acknowledge(&run_id, sequence);
}

pub(crate) fn stream_scan(
    lease: &RunLease,
    scan: impl FnOnce(&mut EventSink<'_>, &CancellationToken) + Send,
    mut send: impl FnMut(ScanBatch) -> Result<(), ScanError>,
) -> Result<(), ScanError> {
    let cancel = &lease.cancel;
    thread::scope(|scope| {
        let (outgoing, incoming) = mpsc::sync_channel(MAX_BATCH);
        let worker = thread::Builder::new()
            .spawn_scoped(scope, move || {
                scan(
                    &mut |event| {
                        if outgoing.send(event).is_err() {
                            cancel.cancel();
                        }
                    },
                    cancel,
                );
            })
            .map_err(|_| ScanError::WorkerFailed)?;
        let result = pump(&incoming, |sequence, events| {
            lease.deliver(sequence, events, &mut send, RECEIPT_TIMEOUT)
        });
        if result.is_err() {
            cancel.cancel();
        }
        drop(incoming);
        worker.join().map_err(|_| ScanError::WorkerFailed)?;
        result
    })
}

fn pump(
    incoming: &Receiver<Event>,
    mut publish: impl FnMut(u32, Vec<Event>) -> Result<(), ScanError>,
) -> Result<(), ScanError> {
    let mut sequence = 0;
    loop {
        let first = match incoming.recv_timeout(IDLE_INTERVAL) {
            Ok(first) => first,
            Err(RecvTimeoutError::Timeout) => {
                publish(sequence, Vec::new())?;
                sequence += 1;
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let deadline = Instant::now() + BATCH_INTERVAL;
        let mut flush = flush_now(&first);
        let mut batch = vec![first];
        while !flush && batch.len() < MAX_BATCH {
            let Ok(next) =
                incoming.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            else {
                break;
            };
            flush = flush_now(&next);
            batch.push(next);
        }
        publish(sequence, batch)?;
        sequence += 1;
    }
}

fn flush_now(event: &Event) -> bool {
    matches!(
        event,
        Event::ScanStarted { .. }
            | Event::Done { .. }
            | Event::Cancelled { .. }
            | Event::Error { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ccs_core::run::{Operation, Totals};

    fn start() -> Event {
        Event::ScanStarted {
            run_id: "current".to_owned(),
            items: Vec::new(),
        }
    }

    fn terminal() -> Event {
        Event::Cancelled {
            run_id: "current".to_owned(),
            operation: Operation::Scan,
        }
    }

    #[test]
    fn batches_preserve_order_and_flush_the_terminal_event() {
        let (sender, incoming) = mpsc::channel();
        let mut events = vec![start()];
        events.extend((0..2 * MAX_BATCH).map(|entries| Event::ItemProgress {
            run_id: "current".to_owned(),
            item_id: "bun".to_owned(),
            totals: Totals {
                entries: entries as u64,
                ..Totals::default()
            },
        }));
        events.push(terminal());
        for event in &events {
            sender.send(event.clone()).unwrap();
        }
        drop(sender);
        let mut delivered = Vec::new();
        let mut lengths = Vec::new();
        pump(&incoming, |sequence, batch| {
            assert_eq!(sequence as usize, lengths.len());
            lengths.push(batch.len());
            delivered.extend(batch);
            Ok(())
        })
        .unwrap();
        assert_eq!(delivered, events);
        assert_eq!(lengths, [1, MAX_BATCH, MAX_BATCH, 1]);
    }

    #[test]
    fn stale_cancellations_and_receipts_leave_the_current_run_alone() {
        let runs = ScanRuns::default();
        drop(runs.begin("previous".to_owned()).unwrap());
        let active = runs.begin("current".to_owned()).unwrap();
        assert!(matches!(
            runs.begin("another".to_owned()),
            Err(ScanError::ScanBusy)
        ));
        runs.cancel(Some("previous"));
        assert!(!active.cancel.is_cancelled());

        let receipt = active.deliver(
            3,
            vec![start()],
            &mut |_| {
                runs.acknowledge("previous", 3);
                runs.acknowledge("current", 2);
                Ok(())
            },
            Duration::ZERO,
        );
        assert_eq!(receipt, Err(ScanError::ReceiverClosed));
        active
            .deliver(
                4,
                vec![terminal()],
                &mut |batch| {
                    runs.acknowledge("current", batch.sequence);
                    Ok(())
                },
                Duration::ZERO,
            )
            .unwrap();
        runs.cancel(Some("current"));
        assert!(active.cancel.is_cancelled());
    }

    #[test]
    fn failed_delivery_cancels_and_joins_the_scan_worker() {
        let runs = ScanRuns::default();
        let active = runs.begin("current".to_owned()).unwrap();
        let result = stream_scan(
            &active,
            |events, cancel| {
                events(start());
                while !cancel.is_cancelled() {
                    events(terminal());
                }
            },
            |_| Err(ScanError::ReceiverClosed),
        );
        assert_eq!(result, Err(ScanError::ReceiverClosed));
        assert!(active.cancel.is_cancelled());
        drop(active);
        assert!(runs.begin("next".to_owned()).is_ok());
    }
}
