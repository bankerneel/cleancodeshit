//! The app's only requests, made by the curl that comes with the system.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use ccs_core::run::CancellationToken;

/// The curl of the system. Never one from `PATH`.
pub(crate) fn system_curl() -> Option<PathBuf> {
    let places = if cfg!(windows) {
        let windows = std::env::var_os("SystemRoot").map(PathBuf::from)?;
        vec![windows.join("System32").join("curl.exe")]
    } else {
        vec![PathBuf::from("/usr/bin/curl"), PathBuf::from("/bin/curl")]
    };
    places
        .into_iter()
        .find(|place| place.is_absolute() && place.is_file())
}

/// One request for the content at a fixed address: HTTPS only, with limits on
/// time and size, and without the person's own curl settings.
pub(crate) struct Request {
    pub(crate) address: String,
    pub(crate) max_bytes: u64,
    /// The longest it may take. One that stands still ends after 30 seconds.
    pub(crate) seconds: u32,
    /// GitHub sends the files of a release from another server.
    pub(crate) redirects: bool,
}

impl Request {
    pub(crate) fn run(
        &self,
        curl: &Path,
        cancel: &CancellationToken,
        mut received: impl FnMut(u64),
    ) -> Option<Vec<u8>> {
        let mut command = Command::new(curl);
        command
            .args(["-q", "--silent", "--fail", "--proto", "=https", "--tlsv1.2"])
            .args(["--connect-timeout", "10"])
            .args(["--max-time", &self.seconds.to_string()])
            .args(["--speed-limit", "1", "--speed-time", "30"])
            .args(["--user-agent", "cleancodeshit"]);
        if self.redirects {
            command.args(["--location", "--max-redirs", "5", "--proto-redir", "=https"]);
        }
        command
            .arg(&self.address)
            // An AppImage points these at its own libraries.
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("LD_PRELOAD")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: no console flashes up.
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn().ok()?;
        let answer = child
            .stdout
            .take()
            .and_then(|output| read_all(output, self.max_bytes, cancel, &mut received));
        if answer.is_none() {
            let _ = child.kill();
        }
        child.wait().ok()?.success().then_some(answer)?
    }
}

/// Reads on another thread, so a cancel does not wait for the next byte.
fn read_all(
    mut output: impl Read + Send + 'static,
    max_bytes: u64,
    cancel: &CancellationToken,
    received: &mut impl FnMut(u64),
) -> Option<Vec<u8>> {
    let (sender, chunks) = mpsc::sync_channel::<io::Result<Vec<u8>>>(4);
    std::thread::spawn(move || {
        loop {
            let mut chunk = vec![0; 64 * 1024];
            let next = match output.read(&mut chunk) {
                Ok(0) => break,
                Ok(length) => {
                    chunk.truncate(length);
                    Ok(chunk)
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => Err(error),
            };
            let end = next.is_err();
            if sender.send(next).is_err() || end {
                break;
            }
        }
    });
    let mut answer = Vec::new();
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        match chunks.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => answer.extend(chunk.ok()?),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Some(answer),
        }
        if answer.len() as u64 > max_bytes {
            return None;
        }
        received(answer.len() as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(address: &str) -> Request {
        Request {
            address: address.to_owned(),
            max_bytes: 1_000_000,
            seconds: 20,
            redirects: false,
        }
    }

    fn run(request: &Request, curl: &Path) -> Option<Vec<u8>> {
        request.run(curl, &CancellationToken::default(), |_| {})
    }

    #[cfg(unix)]
    #[test]
    fn the_request_is_fixed_and_a_bad_curl_ends_in_no_answer() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let folder = std::env::temp_dir().join(format!("ccs-fetch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let script = |name: &str, body: &str| {
            let path = folder.join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            // A write handle that another test's child holds for a moment makes
            // the system refuse to start the file.
            for _ in 0..50 {
                match Command::new(&path)
                    .arg("--probe")
                    .stdout(Stdio::null())
                    .spawn()
                {
                    Ok(mut child) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
            path
        };
        let echo = script("echo", "printf '%s\\n' \"$@\"");
        let address = "https://example.invalid/list";
        let words = |request: &Request| -> Vec<String> {
            String::from_utf8(run(request, &echo).unwrap())
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect()
        };
        let seen = words(&request(address));
        assert_eq!(seen.first().unwrap(), "-q");
        assert_eq!(seen.last().unwrap(), address);
        for pair in [["--proto", "=https"], ["--user-agent", "cleancodeshit"]] {
            assert!(seen.windows(2).any(|two| two == pair));
        }
        assert!(!seen.iter().any(|word| word == "--location"));
        let seen = words(&Request {
            redirects: true,
            ..request(address)
        });
        assert!(
            seen.windows(2)
                .any(|two| two == ["--proto-redir", "=https"])
        );

        let fails = script("fails", "echo '[]'; exit 22");
        assert_eq!(run(&request(address), &fails), None);
        let endless = script("endless", "exec yes");
        assert_eq!(run(&request(address), &endless), None);
        assert_eq!(run(&request(address), &folder.join("missing")), None);

        // A server that says nothing does not hold up a cancel.
        let silent = script("silent", "exec sleep 30");
        let cancel = CancellationToken::default();
        let started = std::time::Instant::now();
        let stop = cancel.clone();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stop.cancel();
        });
        assert_eq!(request(address).run(&silent, &cancel, |_| {}), None);
        assert!(started.elapsed() < Duration::from_secs(10));
        stopper.join().unwrap();
        let _ = fs::remove_dir_all(&folder);
    }

    /// The real curl, if there is one, never speaks to an address without TLS.
    #[test]
    fn plain_http_is_never_contacted() {
        let Some(curl) = system_curl() else { return };
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let address = format!("http://{}/", server.local_addr().unwrap());
        for redirects in [false, true] {
            let request = Request {
                redirects,
                ..request(&address)
            };
            assert_eq!(run(&request, &curl), None);
        }
        assert!(server.accept().is_err());
    }
}
