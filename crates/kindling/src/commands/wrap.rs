//! `wrap -- <command...>` — run a command and capture it as a `command`
//! observation, then propagate the child's exit code.
//!
//! Mirrors the `log` verb's write path (in-process service or `--via-daemon`
//! client) but sources the observation from a spawned subprocess rather than an
//! explicit string.
//!
//! Relay and capture are kept separate on purpose:
//!
//! * **Relay** (transparent mode) forwards the child's raw bytes to the parent
//!   stdout/stderr live and unbounded, so `wrap` behaves like the wrapped
//!   command and never corrupts or truncates its output.
//! * **Capture** keeps only a bounded prefix per stream, decoded lossily and
//!   truncated at a whitespace boundary so a secret token is never split (a
//!   split token could dodge the service sanitizer's minimum-length rule).
//!   When the prefix has no complete token, capture keeps only the truncation
//!   marker. The service still masks secrets in the stored provenance.
//!
//! A recording failure is reported on stderr and does not replace the child's
//! exit code, so a script never retries a command whose side effects already
//! completed.
//!
//! **Output after the command exits (#385).** A background process the command
//! started inherits its stdout/stderr pipes and can hold them open long after
//! the command itself has exited. `wrap` keeps relaying and capturing for up
//! to [`DRAIN_GRACE`] after the direct child exits, then records what it has
//! and exits with the child's code instead of waiting for the descendant.
//! Once `wrap` has exited, a descendant that writes to the inherited pipe gets
//! `EPIPE` (or `SIGPIPE`), as it would in a shell pipeline whose reader ended.

use std::io::{Read, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kindling_service::AppendObservationOptions;
use kindling_types::{ObservationInput, ObservationKind};

use crate::cli::WrapArgs;
use crate::commands::{resolve_repo, scope_from};
use crate::output::format_json;
use crate::{build_client, open_service, runtime, CliError};

/// Maximum captured stdout/stderr length (chars) recorded in provenance.
const MAX_CAPTURE: usize = 2_000;

/// Byte budget kept per stream before the char-level, token-safe truncation.
/// Generous enough that the char truncation (not the byte cap) decides the
/// boundary for any realistic output, while still bounding memory for chatty
/// commands.
const CAPTURE_BYTES: usize = 16 * 1024;

/// How long `wrap` keeps draining the child's output pipes after the direct
/// child exits. Output a background descendant writes after this is neither
/// relayed nor captured (#385).
const DRAIN_GRACE: Duration = Duration::from_secs(2);

pub fn run(args: WrapArgs, via_daemon: bool) -> Result<i32, CliError> {
    // Default the repo scope to the enclosing git root so `search` finds it.
    let repo = resolve_repo(args.repo.as_deref());
    let scope = scope_from(args.session.as_deref(), repo.as_deref());

    // Open the write target before running the child, so `--via-daemon --db`
    // (or a DB open failure) is rejected up front — consistent with `log`.
    let backend = if via_daemon {
        WriteBackend::Daemon(build_client(args.common.db.as_deref())?)
    } else {
        WriteBackend::Embedded(open_service(args.common.db.as_deref())?.0)
    };

    // In JSON mode we suppress relay (the observation JSON owns stdout); in
    // transparent mode we relay the child's raw bytes live.
    let (code, stdout, stderr) = spawn_and_capture(&args.command, !args.common.json)?;
    let command_line = args.command.join(" ");

    let input = ObservationInput {
        id: None,
        kind: ObservationKind::Command,
        content: command_line.clone(),
        provenance: Some(wrap_provenance(&command_line, code, &stdout, &stderr)),
        ts: None,
        scope_ids: scope,
        redacted: Some(false),
    };

    // A recording failure must not replace the child's exit status: report it
    // on stderr and still return the child's code. Relay already happened.
    let observation = match backend {
        WriteBackend::Daemon(client) => match runtime()?.block_on(async move {
            client
                .append_observation(input, args.capsule.clone(), None)
                .await
        }) {
            Ok(outcome) => outcome.observation,
            Err(err) => {
                eprintln!("warning: failed to record wrap observation: {err}");
                return Ok(code);
            }
        },
        WriteBackend::Embedded(service) => {
            match service.append_observation(
                input,
                AppendObservationOptions {
                    capsule_id: args.capsule.clone(),
                    validate: true,
                },
            ) {
                Ok(outcome) => outcome.observation,
                Err(err) => {
                    eprintln!("warning: failed to record wrap observation: {err}");
                    return Ok(code);
                }
            }
        }
    };

    if args.common.json {
        println!("{}", format_json(&observation, true)?);
    }

    Ok(code)
}

/// The write path selected by `--via-daemon`, opened before the child runs.
enum WriteBackend {
    Daemon(kindling_client::Client),
    Embedded(kindling_service::KindlingService),
}

/// Spawn `argv`, streaming its stdout/stderr to the parent (when `relay`) while
/// keeping a bounded capture of each stream. Returns the exit code and the
/// token-safe truncated captures.
fn spawn_and_capture(argv: &[String], relay: bool) -> Result<(i32, String, String), CliError> {
    let (program, args) = argv.split_first().ok_or_else(|| {
        CliError::Invalid(
            "wrap requires a command to run (e.g. `kindling wrap -- echo hi`)".to_string(),
        )
    })?;

    let mut child = Command::new(program.as_str())
        .args(args.iter().map(String::as_str))
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| CliError::Invalid(format!("failed to run '{program}': {e}")))?;

    let child_out = child
        .stdout
        .take()
        .ok_or_else(|| CliError::Invalid(format!("failed to capture '{program}' stdout")))?;
    let child_err = child
        .stderr
        .take()
        .ok_or_else(|| CliError::Invalid(format!("failed to capture '{program}' stderr")))?;

    let out_target: Box<dyn Write + Send> = if relay {
        Box::new(std::io::stdout())
    } else {
        Box::new(std::io::sink())
    };
    let err_target: Box<dyn Write + Send> = if relay {
        Box::new(std::io::stderr())
    } else {
        Box::new(std::io::sink())
    };

    let cap_out = Arc::new(Mutex::new(Capture::new()));
    let cap_err = Arc::new(Mutex::new(Capture::new()));

    // Each drain thread reports on `done` when its stream reaches EOF (or its
    // relay fails), so the wait below can be bounded.
    let (done_tx, done) = mpsc::channel::<()>();
    let t_out = thread::spawn({
        let cap = Arc::clone(&cap_out);
        let done_tx = done_tx.clone();
        move || {
            drain(child_out, out_target, cap);
            let _ = done_tx.send(());
        }
    });
    let t_err = thread::spawn({
        let cap = Arc::clone(&cap_err);
        move || {
            drain(child_err, err_target, cap);
            let _ = done_tx.send(());
        }
    });

    let status = child.wait()?;
    if wait_for_drains(&done, 2, DRAIN_GRACE) {
        let _ = t_out.join();
        let _ = t_err.join();
    }
    // Otherwise a descendant still holds a pipe open. The drain threads are
    // left blocked on their reads and end with the process; the captures are
    // read as they stand.

    let code = exit_status_code(status);
    let out = cap_out.lock().unwrap().finish();
    let err = cap_err.lock().unwrap().finish();
    Ok((code, out, err))
}

/// Wait until `expected` drain threads have reported on `done`, or `grace`
/// has passed. Returns `true` when every drain finished, so its thread can be
/// joined without blocking.
///
/// A drain thread that ends without reporting (it panicked) drops its sender;
/// once every sender is gone no report can still arrive, so that also counts
/// as finished.
fn wait_for_drains(done: &mpsc::Receiver<()>, expected: usize, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    let mut finished = 0;
    while finished < expected {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match done.recv_timeout(remaining) {
            Ok(()) => finished += 1,
            Err(mpsc::RecvTimeoutError::Disconnected) => return true,
            Err(mpsc::RecvTimeoutError::Timeout) => return false,
        }
    }
    true
}

/// Drain a child stream: append every chunk to the bounded `capture` and relay
/// it to `writer`.
///
/// When relaying fails (typically a closed downstream pipe, as in
/// `kindling wrap -- yes | head -n 1`), stop reading. Returning drops `reader`,
/// which closes our end of the child's pipe, so the child gets `SIGPIPE` or
/// `EPIPE` on its next write and ends as it would in a plain pipeline, instead
/// of producing into a pipe nobody reads.
fn drain<R: Read, W: Write + Send>(mut reader: R, mut writer: W, capture: Arc<Mutex<Capture>>) {
    let mut buf = [0u8; 8192];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => {
                capture.lock().unwrap().eof = true;
                break;
            }
            Ok(n) => n,
            Err(_) => break,
        };
        capture.lock().unwrap().push(&buf[..n]);
        if writer
            .write_all(&buf[..n])
            .and_then(|()| writer.flush())
            .is_err()
        {
            break;
        }
    }
}

/// A bounded raw-byte buffer per stream, decoded lossily and token-safe
/// truncated on finish.
struct Capture {
    bytes: Vec<u8>,
    cap: usize,
    eof: bool,
}

impl Capture {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            cap: CAPTURE_BYTES,
            eof: false,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        let remaining = self.cap.saturating_sub(self.bytes.len());
        if remaining > 0 {
            self.bytes
                .extend_from_slice(&chunk[..remaining.min(chunk.len())]);
        }
    }

    fn finish(&self) -> String {
        token_safe_truncate(&String::from_utf8_lossy(&self.bytes), MAX_CAPTURE, self.eof)
    }
}

/// Truncate `s` to at most `max_chars`, cutting at the last whitespace boundary
/// so the capture only retains complete tokens. A stream read to EOF or a
/// trailing whitespace boundary also proves the final token is complete.
fn token_safe_truncate(s: &str, max_chars: usize, eof: bool) -> String {
    let (head, at_boundary) = match s.char_indices().nth(max_chars) {
        Some((cut, next)) => (&s[..cut], next.is_whitespace()),
        None if eof || s.is_empty() || s.ends_with(char::is_whitespace) => return s.to_string(),
        None => (s, false),
    };
    let complete = if at_boundary {
        head.trim_end()
    } else {
        head.rsplit_once(char::is_whitespace)
            .map_or("", |(prefix, _)| prefix)
    };
    if complete.is_empty() {
        "...".to_string()
    } else {
        format!("{complete} ...")
    }
}

fn wrap_provenance(
    command: &str,
    code: i32,
    stdout: &str,
    stderr: &str,
) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    map.insert(
        "source".to_string(),
        serde_json::Value::String("cli".to_string()),
    );
    map.insert(
        "command".to_string(),
        serde_json::Value::String(command.to_string()),
    );
    map.insert("exitCode".to_string(), serde_json::Value::from(code));
    map.insert(
        "stdout".to_string(),
        serde_json::Value::String(stdout.to_string()),
    );
    map.insert(
        "stderr".to_string(),
        serde_json::Value::String(stderr.to_string()),
    );
    map
}

#[cfg(unix)]
fn exit_status_code(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

#[cfg(not(unix))]
fn exit_status_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_safe_truncate_keeps_short_strings_whole() {
        assert_eq!(token_safe_truncate("short", 100, true), "short");
        assert_eq!(token_safe_truncate("", 100, true), "");
    }

    #[test]
    fn token_safe_truncate_cuts_at_whitespace() {
        let s = "one two three four five six";
        let out = token_safe_truncate(s, 8, true);
        // "one two " is 8 chars; the cut lands on the trailing whitespace, so
        // the result is "one two ..." (no partial token).
        assert_eq!(out, "one two ...");
        assert_eq!(token_safe_truncate("whole rest", 5, true), "whole ...");
    }

    #[test]
    fn token_safe_truncate_never_splits_a_token() {
        assert_eq!(
            token_safe_truncate("first_unbroken_word tail", 12, true),
            "..."
        );
        assert_eq!(token_safe_truncate(" first_unbroken_word", 12, true), "...");
        assert_eq!(
            token_safe_truncate("short long_unbroken_word", 12, true),
            "short ..."
        );
    }

    /// An endless reader that counts how often it was read.
    struct Endless {
        reads: usize,
    }

    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            // A bound so a regression fails the assertion instead of hanging.
            if self.reads > 1_000 {
                return Ok(0);
            }
            buf[0] = b'y';
            Ok(1)
        }
    }

    /// A writer whose reader has gone away.
    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn drain_stops_reading_when_the_relay_target_is_closed() {
        let mut reader = Endless { reads: 0 };
        let capture = Arc::new(Mutex::new(Capture::new()));
        drain(&mut reader, ClosedPipe, Arc::clone(&capture));
        assert_eq!(
            reader.reads, 1,
            "drain must stop after the first failed relay"
        );
        // Closing the relay can leave the last captured token incomplete.
        assert_eq!(capture.lock().unwrap().finish(), "...");
    }

    #[test]
    fn capture_distinguishes_eof_from_an_incomplete_snapshot() {
        let mut capture = Capture::new();
        assert_eq!(capture.finish(), "");
        capture.push(b"complete ");
        assert_eq!(capture.finish(), "complete ");
        capture.push(b"buffered");
        assert_eq!(capture.finish(), "complete ...");
        let capture = Arc::new(Mutex::new(capture));
        drain(std::io::empty(), std::io::sink(), Arc::clone(&capture));
        assert_eq!(capture.lock().unwrap().finish(), "complete buffered");
    }

    #[test]
    fn wait_for_drains_returns_once_every_drain_reports() {
        let (tx, rx) = mpsc::channel();
        tx.send(()).unwrap();
        tx.send(()).unwrap();
        assert!(wait_for_drains(&rx, 2, Duration::from_secs(5)));
    }

    #[test]
    fn wait_for_drains_gives_up_after_the_grace_period() {
        // One drain reported; the other is still blocked (its sender is
        // alive), as when a descendant holds the pipe open.
        let (tx, rx) = mpsc::channel();
        tx.send(()).unwrap();
        let started = Instant::now();
        assert!(!wait_for_drains(&rx, 2, Duration::from_millis(50)));
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(tx);
    }

    #[test]
    fn wait_for_drains_treats_dropped_senders_as_finished() {
        let (tx, rx) = mpsc::channel::<()>();
        drop(tx);
        assert!(wait_for_drains(&rx, 2, Duration::from_secs(5)));
    }
}
