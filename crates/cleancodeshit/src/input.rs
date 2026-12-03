//! Reading answers without ever blocking Ctrl+C.
//!
//! A blocked console read cannot be woken from another thread, so the read
//! runs on its own thread, one line per request, and the caller waits on a
//! channel with a short timeout. When Ctrl+C raises the cancellation token the
//! caller stops waiting at once and the run ends. The read thread is left
//! behind and dies with the process.

use std::io::{self, BufRead};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use ccs_core::run::CancellationToken;

use crate::flow::{Line, LineSource};

const POLL: Duration = Duration::from_millis(50);

type Answer = io::Result<Option<String>>;

pub struct StdinLines {
    requests: mpsc::Sender<()>,
    answers: mpsc::Receiver<Answer>,
}

impl StdinLines {
    pub fn spawn() -> Self {
        let (request_tx, request_rx) = mpsc::channel::<()>();
        let (answer_tx, answer_rx) = mpsc::channel::<Answer>();
        thread::spawn(move || {
            let stdin = io::stdin();
            while request_rx.recv().is_ok() {
                let mut text = String::new();
                let answer = stdin
                    .lock()
                    .read_line(&mut text)
                    .map(|read| (read > 0).then_some(text));
                let finished = !matches!(answer, Ok(Some(_)));
                if answer_tx.send(answer).is_err() || finished {
                    break;
                }
            }
        });
        Self {
            requests: request_tx,
            answers: answer_rx,
        }
    }
}

impl LineSource for StdinLines {
    fn read_line(&mut self, cancel: &CancellationToken) -> Line {
        if cancel.is_cancelled() {
            return Line::Interrupted;
        }
        if self.requests.send(()).is_err() {
            return Line::Eof;
        }
        loop {
            match self.answers.recv_timeout(POLL) {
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
