//! Reading answers without ever blocking Ctrl+C.
//!
//! A blocked console read cannot be woken from another thread, so the read
//! runs on its own thread, one line per request, and the caller waits on a
//! channel with a short timeout. When Ctrl+C raises the cancellation token the
//! caller stops waiting at once and the run ends. The read thread is left
//! behind and dies with the process.
//!
//! The thread starts the first time a prompt needs an answer, so a run that
//! never asks (`--list`, `--dry-run`, `--select ... --yes`) never starts one.
//! If the thread cannot be started the failure reaches the caller as
//! [`Line::Failed`] instead of ending the process.

use std::io::{self, BufRead};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use ccs_core::run::CancellationToken;

use crate::flow::{Line, LineSource};

const POLL: Duration = Duration::from_millis(50);

type Answer = io::Result<Option<String>>;

/// Reads one line into the buffer and returns how many bytes it read.
type ReadFn = Box<dyn FnMut(&mut String) -> io::Result<usize> + Send>;

struct Worker {
    requests: mpsc::Sender<()>,
    answers: mpsc::Receiver<Answer>,
}

impl Worker {
    fn start(mut read: ReadFn) -> io::Result<Self> {
        let (request_tx, request_rx) = mpsc::channel::<()>();
        let (answer_tx, answer_rx) = mpsc::channel::<Answer>();
        thread::Builder::new()
            .name("answer-reader".to_owned())
            .spawn(move || {
                while request_rx.recv().is_ok() {
                    let mut text = String::new();
                    let answer = read(&mut text).map(|bytes| (bytes > 0).then_some(text));
                    let finished = !matches!(answer, Ok(Some(_)));
                    if answer_tx.send(answer).is_err() || finished {
                        break;
                    }
                }
            })?;
        Ok(Self {
            requests: request_tx,
            answers: answer_rx,
        })
    }
}

pub struct StdinLines {
    /// Taken when the thread starts.
    reader: Option<ReadFn>,
    worker: Option<Worker>,
}

impl StdinLines {
    /// Reads from standard input. Nothing starts until the first prompt.
    pub fn new() -> Self {
        Self::with_reader(Box::new(|text| io::stdin().lock().read_line(text)))
    }

    fn with_reader(reader: ReadFn) -> Self {
        Self {
            reader: Some(reader),
            worker: None,
        }
    }

    /// Whether the read thread has been started.
    #[cfg(test)]
    fn started(&self) -> bool {
        self.worker.is_some()
    }

    fn worker(&mut self) -> io::Result<&Worker> {
        if self.worker.is_none() {
            let Some(reader) = self.reader.take() else {
                return Err(io::Error::other("the answer reader is not available"));
            };
            self.worker = Some(Worker::start(reader)?);
        }
        self.worker
            .as_ref()
            .ok_or_else(|| io::Error::other("the answer reader is not available"))
    }
}

impl LineSource for StdinLines {
    fn read_line(&mut self, cancel: &CancellationToken) -> Line {
        if cancel.is_cancelled() {
            return Line::Interrupted;
        }
        let worker = match self.worker() {
            Ok(worker) => worker,
            Err(error) => return Line::Failed(error.to_string()),
        };
        if worker.requests.send(()).is_err() {
            return Line::Eof;
        }
        loop {
            match worker.answers.recv_timeout(POLL) {
                Ok(Ok(Some(text))) => {
                    return Line::Text(text.trim_end_matches(['\r', '\n']).to_owned());
                }
                Ok(Ok(None) | Err(_)) | Err(RecvTimeoutError::Disconnected) => return Line::Eof,
                Err(RecvTimeoutError::Timeout) => {
                    if cancel.is_cancelled() {
                        return Line::Interrupted;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn lines(text: &'static str) -> StdinLines {
        let mut cursor = Cursor::new(text.as_bytes());
        StdinLines::with_reader(Box::new(move |buffer| cursor.read_line(buffer)))
    }

    #[test]
    fn nothing_starts_until_an_answer_is_needed() {
        let source = lines("y\n");
        assert!(!source.started());
    }

    #[test]
    fn a_cancelled_run_never_starts_the_reader() {
        let mut source = lines("y\n");
        let cancel = CancellationToken::default();
        cancel.cancel();
        assert_eq!(source.read_line(&cancel), Line::Interrupted);
        assert!(!source.started());
    }

    #[test]
    fn the_first_answer_starts_the_reader_and_lines_come_back_in_order() {
        let mut source = lines("one\r\ntwo\n");
        let cancel = CancellationToken::default();
        assert_eq!(source.read_line(&cancel), Line::Text("one".to_owned()));
        assert!(source.started());
        assert_eq!(source.read_line(&cancel), Line::Text("two".to_owned()));
        assert_eq!(source.read_line(&cancel), Line::Eof);
    }

    #[test]
    fn a_read_error_ends_the_input_like_a_closed_stream() {
        let mut source = StdinLines::with_reader(Box::new(|_| Err(io::Error::other("broken"))));
        let cancel = CancellationToken::default();
        assert_eq!(source.read_line(&cancel), Line::Eof);
    }

    #[test]
    fn a_reader_that_is_gone_is_reported_not_unwrapped() {
        let mut source = lines("y\n");
        source.reader = None;
        let cancel = CancellationToken::default();
        let Line::Failed(message) = source.read_line(&cancel) else {
            panic!("expected a failure");
        };
        assert!(message.contains("not available"), "{message}");
    }
}
