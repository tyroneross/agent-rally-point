// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Concurrency invariant for the mutation watchdog.
//!
//! N parallel `rally say handoff` invocations race against ONE temp rally
//! room. A pinned-low subset is forced to overrun the watchdog budget
//! (`RALLY_TEST_BLOCK_MS`) before their durable append lands, so they must
//! fail CLOSED (exit 4, `watchdog-timeout-uncommitted-mutation`) and leave
//! zero trace. One worker is interrupted AFTER its append commits
//! (`RALLY_TEST_PANIC_AFTER_COMMIT`), so it must report success with an
//! explicit `committed:true` / `projection_complete:false` signal. The rest
//! run with a generous budget and no induced block, so they simply succeed.
//!
//! After all processes complete, replay the room and assert: every
//! success-reporting invocation (`ok:true`, or `committed:true`) left EXACTLY
//! ONE fact bearing its marker subject (no silent drop, no duplicate), and
//! every uncommitted-timeout invocation left ZERO facts bearing its marker.
//!
//! The overrun conditions are induced via env seams, not ambient latency —
//! the pinned budget (200ms) sits well below the induced block (800ms), so
//! the assertions are falsifiable rather than a function of host speed.

#[path = "../../test-support/temp_root.rs"]
mod temp_root;
use temp_root::TempRoot;

use rusqlite::Connection;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ── Daemon-serving mode (BACKLOG S-P3, Chunk D / F4) ─────────────────────────
//
// Gated behind `RALLY_TEST_RALLYD=1`. When set, the test starts a rallyd daemon
// on the temp room (blocking on a ping-ready status) BEFORE spawning the
// parallel `rally say` subprocesses, which discover it via `.rally/rallyd.sock.addr`
// (cwd = temp room) and route every store op over the socket. When UNSET the
// test runs EXACTLY as today — the no-daemon default path is byte-identical
// (F2), preserving the accepted known #50 flake by design.
//
// Pre-commit blocking occurs before store routing in either mode. The direct
// append's interruption seam also checks the committed watchdog envelope.
// Routed mode checks exactly-once replay without requiring a client-side
// interruption; the daemon owns its append and projection.

const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// A rallyd daemon serving `cwd`, torn down (SIGTERM → wait) on Drop. Started
/// only when `RALLY_TEST_RALLYD=1`; otherwise [`maybe_start_daemon`] returns
/// `None` and the test runs on the no-daemon default path.
struct DaemonHandle {
    child: Child,
}

fn maybe_start_daemon(cwd: &Path, home: &Path) -> Option<DaemonHandle> {
    // Only in daemon-serving mode; `?` returns None when the gate env is unset.
    std::env::var_os("RALLY_TEST_RALLYD")?;
    let log = fs::File::create(cwd.join(".rally").join("rallyd-serve.log"))
        .or_else(|_| {
            fs::create_dir_all(cwd.join(".rally"))?;
            fs::File::create(cwd.join(".rally").join("rallyd-serve.log"))
        })
        .expect("create daemon log");
    let child = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(cwd)
        .env("HOME", home)
        .args(["daemon", "serve", "--idle-exit-secs", "180"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .spawn()
        .expect("spawn rally daemon serve");
    let handle = DaemonHandle { child };

    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        let out = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(cwd)
            .env("HOME", home)
            .args(["daemon", "status", "--json"])
            .output();
        if let Ok(out) = out
            && out.status.success()
            && serde_json::from_slice::<Value>(&out.stdout)
                .ok()
                .map(|v| v["data"]["daemon"]["live"] == Value::Bool(true))
                .unwrap_or(false)
        {
            return Some(handle);
        }
        thread::sleep(Duration::from_millis(50));
    }
    let log = fs::read_to_string(cwd.join(".rally").join("rallyd-serve.log")).unwrap_or_default();
    panic!("RALLY_TEST_RALLYD=1 but daemon never became ready; serve log:\n{log}");
}

impl Drop for DaemonHandle {
    fn drop(&mut self) {
        // SAFETY: kill(2) on our own spawned child.
        unsafe {
            kill(self.child.id() as i32, SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                _ => {
                    unsafe {
                        kill(self.child.id() as i32, SIGKILL);
                    }
                    let _ = self.child.wait();
                    break;
                }
            }
        }
    }
}

struct TempRoom {
    cwd: PathBuf,
    home: PathBuf,
    _roots: Vec<TempRoot>,
}

impl TempRoom {
    fn new(name: &str) -> Self {
        let cwd = temp_path(&format!("watchdog-concurrency-{name}-cwd"));
        let home = temp_path(&format!("watchdog-concurrency-{name}-home"));
        fs::create_dir_all(cwd.join(".git")).expect("create temp .git");
        fs::create_dir_all(&home).expect("create temp HOME");
        Self {
            cwd: cwd.to_path_buf(),
            home: home.to_path_buf(),
            _roots: vec![cwd, home],
        }
    }

    fn rally(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rally"));
        cmd.current_dir(&self.cwd).env("HOME", &self.home);
        cmd
    }

    fn room_json(&self) -> Value {
        let output = self
            .rally()
            .args(["room", "--json", "--timeout-ms", "15000"])
            .output()
            .expect("spawn rally room");
        assert!(
            output.status.success(),
            "room replay failed: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        stdout_json(&output)
    }
}

fn temp_path(name: &str) -> TempRoot {
    TempRoot::new(name)
}

fn stdout_json(output: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(stdout.trim()).unwrap_or_else(|err| {
        panic!("stdout must be JSON: {err}\nstdout={stdout}");
    })
}

fn open_handoff_subject_count(room: &Value, subject: &str) -> usize {
    match room["data"]["room"]["open_handoffs"].as_array() {
        Some(handoffs) => handoffs
            .iter()
            .filter(|fact| fact["subject"] == subject)
            .count(),
        None => 0,
    }
}

fn unique_subject(label: &str, index: usize) -> String {
    format!(
        "watchdog-concurrency-{label}-{index}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

#[cfg(unix)]
#[test]
fn default_status_posts_wait_out_transient_contention_and_commit_once() {
    use std::os::fd::AsRawFd;
    let room = TempRoom::new("status-default-budget");
    let rally_dir = room.cwd.join(".rally");
    fs::create_dir_all(&rally_dir).unwrap();
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(rally_dir.join("direct.owner.lock"))
        .unwrap();
    // SAFETY: hold only this fixture's lock on an owned file descriptor.
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let subjects = (0..3)
        .map(|i| unique_subject("status-default", i))
        .collect::<Vec<_>>();
    let mut children = subjects
        .iter()
        .map(|subject| {
            room.rally()
                .env_remove("RALLY_HOOK_TIMEOUT_MS")
                .args([
                    "say",
                    "artifact",
                    "--tool",
                    "codex:status",
                    "--subject",
                    subject,
                    "--json",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect::<Vec<_>>();
    // Longer than the former ~2s routing corridor. Every child must still be
    // waiting rather than abandoning an ordinary short burst as overload.
    thread::sleep(Duration::from_millis(2400));
    for child in &mut children {
        assert!(
            child.try_wait().unwrap().is_none(),
            "status post refused before transient contention cleared"
        );
    }
    // Drain every child before releasing the lock: a later child may win
    // ownership and fill its output pipe while the first child waits for it.
    // Waiting in launch order would then manufacture ownership contention.
    let readers = children
        .into_iter()
        .map(|child| thread::spawn(move || child.wait_with_output().unwrap()))
        .collect::<Vec<_>>();
    drop(lock);
    for reader in readers {
        let output = reader.join().unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let response = stdout_json(&output);
        assert_eq!(response["data"]["say"]["committed"], true);
        assert_eq!(response["data"]["say"]["projection_complete"], true);
    }
    let facts = fs::read_dir(rally_dir.join("log"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .flat_map(|path| {
            fs::read_to_string(path)
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .map(|line| serde_json::from_str::<Value>(&line).unwrap())
        .collect::<Vec<_>>();
    for subject in subjects {
        assert_eq!(
            facts
                .iter()
                .filter(|fact| fact["payload"]["subject"] == subject)
                .count(),
            1,
            "{subject}"
        );
    }
}

#[test]
fn thirty_two_cold_direct_commands_are_lossless_and_integral() {
    const N: usize = 32;
    const BOUNDED_WAIT_MS: &str = "60000";
    let room = TempRoom::new("cold-direct-32");
    let mut subjects = Vec::with_capacity(N);
    let mut handles = Vec::with_capacity(N);

    // Do not seed or start a daemon: all 32 processes race the same cold room
    // and must serialize through direct.owner.lock within the declared bound.
    for i in 0..N {
        let subject = unique_subject("cold-direct", i);
        subjects.push(subject.clone());
        let cwd = room.cwd.clone();
        let home = room.home.clone();
        handles.push(thread::spawn(move || {
            Command::new(env!("CARGO_BIN_EXE_rally"))
                .current_dir(cwd)
                .env("HOME", home)
                .args([
                    "say",
                    "artifact",
                    "--tool",
                    &format!("codex:cold-{i}"),
                    "--subject",
                    &subject,
                    "--uri",
                    &format!("file:src/cold-{i}.rs"),
                    "--json",
                    "--timeout-ms",
                    BOUNDED_WAIT_MS,
                ])
                .output()
                .expect("spawn cold direct command")
        }));
    }

    let outputs: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("cold direct thread must not panic"))
        .collect();
    for (subject, output) in subjects.iter().zip(&outputs) {
        assert!(
            output.status.success(),
            "{subject} exceeded bounded ownership wait or failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let payload = stdout_json(output);
        assert_eq!(payload["ok"], true, "{subject} returned ambiguous success");
    }

    let mut observed = std::collections::BTreeMap::<String, usize>::new();
    for entry in fs::read_dir(room.cwd.join(".rally/log")).expect("read canonical log dir") {
        let path = entry.expect("read log entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        for line in fs::read_to_string(path)
            .expect("read canonical segment")
            .lines()
        {
            let row: Value = serde_json::from_str(line).expect("canonical row must parse");
            if row["payload"]["kind"] == "artifact"
                && let Some(subject) = row["payload"]["subject"].as_str()
                && subjects.iter().any(|expected| expected == subject)
            {
                *observed.entry(subject.to_string()).or_default() += 1;
            }
        }
    }
    for subject in &subjects {
        assert_eq!(
            observed.get(subject),
            Some(&1),
            "success/ledger mismatch for {subject}: silent loss or duplicate"
        );
    }

    let quarantine: Vec<_> = fs::read_dir(room.cwd.join(".rally"))
        .expect("read .rally")
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains("facts.db.corrupt")
        })
        .collect();
    assert!(
        quarantine.is_empty(),
        "cold direct run quarantined facts.db"
    );

    let db = Connection::open(room.cwd.join(".rally/facts.db")).expect("open facts.db");
    let integrity: String = db
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .expect("run sqlite integrity_check");
    assert_eq!(integrity, "ok", "facts.db integrity failure");
}

/// The overrun budget for the uncommitted-timeout group: well below the
/// induced pre-append block below, so a timeout is deterministic rather than
/// a race against host scheduling.
const PINNED_TIMEOUT_MS: &str = "200";
/// The pre-append block for the uncommitted-timeout group: 4x the pinned
/// budget, so the overrun margin holds even under scheduler noise on a
/// loaded CI runner.
const INDUCED_BLOCK_MS: &str = "800";
/// A generous budget for invocations that are not meant to race the
/// watchdog. The committed interruption shares this harness allowance;
/// reaching an actual commit, rather than a short timer, selects its state.
const GENEROUS_TIMEOUT_MS: &str = "20000";

enum Expectation {
    /// Must fail closed: exit 4, ok:false, watchdog-timeout-uncommitted-mutation,
    /// zero facts landed under its marker.
    UncommittedTimeout,
    /// Must succeed: either a plain ok:true (no watchdog involvement) or a
    /// committed-but-slow-projection ok:true with committed:true. Exactly one
    /// fact must land under its marker either way.
    Success,
}

struct Invocation {
    subject: String,
    expectation: Expectation,
}

/// Spawn one `rally say handoff` subprocess against the shared room, applying
/// the env seams that pin its overrun behavior.
#[allow(clippy::too_many_arguments)]
fn spawn_say(
    cwd: PathBuf,
    home: PathBuf,
    subject: String,
    timeout_ms: &'static str,
    block_ms: Option<&'static str>,
    interrupt_after_commit: bool,
) -> thread::JoinHandle<Output> {
    thread::spawn(move || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rally"));
        cmd.current_dir(cwd).env("HOME", home).args([
            "say",
            "handoff",
            "--tool",
            "codex",
            "--subject",
            &subject,
            "--json",
            "--timeout-ms",
            timeout_ms,
        ]);
        if let Some(block_ms) = block_ms {
            cmd.env("RALLY_TEST_BLOCK_MS", block_ms);
        }
        if interrupt_after_commit {
            cmd.env("RALLY_TEST_PANIC_AFTER_COMMIT", "1");
        }
        cmd.output().expect("spawn mutating rally command")
    })
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "requires debug-only clock or watchdog injection"
)]
fn parallel_say_invocations_never_drop_or_duplicate_facts() {
    let room = TempRoom::new("invariant");

    // Daemon-serving mode (F4) when RALLY_TEST_RALLYD=1: start rallyd on the
    // room BEFORE spawning the parallel subprocesses, so they route. Held alive
    // (incl. through the final replay) until end of function. No-op otherwise —
    // the no-daemon default path is byte-identical (F2).
    let daemon_guard = maybe_start_daemon(&room.cwd, &room.home);
    let daemon_mode = daemon_guard.is_some();

    // 3 invocations pinned to overrun BEFORE commit -> must fail closed.
    // 1 invocation interrupted AFTER commit -> must report
    //   committed-but-projection-slow success.
    // 4 invocations with a generous budget and no induced block -> must
    //   simply succeed.
    let mut invocations = Vec::new();
    let mut handles = Vec::new();

    for i in 0..3 {
        let subject = unique_subject("uncommitted", i);
        handles.push(spawn_say(
            room.cwd.clone(),
            room.home.clone(),
            subject.clone(),
            PINNED_TIMEOUT_MS,
            Some(INDUCED_BLOCK_MS),
            false,
        ));
        invocations.push(Invocation {
            subject,
            expectation: Expectation::UncommittedTimeout,
        });
    }

    {
        let subject = unique_subject("committed-slow", 0);
        handles.push(spawn_say(
            room.cwd.clone(),
            room.home.clone(),
            subject.clone(),
            GENEROUS_TIMEOUT_MS,
            None,
            true,
        ));
        invocations.push(Invocation {
            subject,
            expectation: Expectation::Success,
        });
    }

    for i in 0..4 {
        let subject = unique_subject("plain-success", i);
        handles.push(spawn_say(
            room.cwd.clone(),
            room.home.clone(),
            subject.clone(),
            GENEROUS_TIMEOUT_MS,
            None,
            false,
        ));
        invocations.push(Invocation {
            subject,
            expectation: Expectation::Success,
        });
    }

    assert_eq!(handles.len(), 8, "fixture needs 3 failures and 5 successes");
    assert_eq!(invocations.len(), handles.len());

    let outputs: Vec<Output> = handles
        .into_iter()
        .map(|handle| handle.join().expect("subprocess thread must not panic"))
        .collect();

    for (invocation, output) in invocations.iter().zip(outputs.iter()) {
        // Name the guilty invocation BEFORE parsing: a bare `stdout_json`
        // panic on empty/garbled output cannot tell WHICH of the 8 processes
        // (or which expectation group) misbehaved, nor its exit code and
        // stderr — the three facts a flake diagnosis needs.
        assert!(
            !output.stdout.is_empty(),
            "subject {} produced EMPTY stdout; exit={:?} stderr={}",
            invocation.subject,
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        let payload = stdout_json(output);
        match invocation.expectation {
            Expectation::UncommittedTimeout => {
                assert_eq!(
                    output.status.code(),
                    Some(4),
                    "subject {} must fail closed on uncommitted timeout; stderr={}",
                    invocation.subject,
                    String::from_utf8_lossy(&output.stderr)
                );
                assert_eq!(
                    payload["ok"], false,
                    "subject {} uncommitted timeout must report ok:false",
                    invocation.subject
                );
                assert_eq!(
                    payload["error"]["code"], "watchdog-timeout-uncommitted-mutation",
                    "subject {} must carry the uncommitted-mutation error code",
                    invocation.subject
                );
                assert_eq!(
                    payload["data"]["watchdog"]["committed"], false,
                    "subject {} must not claim committed",
                    invocation.subject
                );
            }
            Expectation::Success => {
                assert_eq!(
                    output.status.code(),
                    Some(0),
                    "subject {} must succeed; stderr={}",
                    invocation.subject,
                    String::from_utf8_lossy(&output.stderr)
                );
                assert_eq!(
                    payload["ok"], true,
                    "subject {} must report ok:true",
                    invocation.subject
                );
            }
        }
    }

    // The committed-but-slow-projection invocation additionally carries the
    // explicit commit signal so a retrying caller would know not to re-post.
    //
    // The direct append interrupts after canonical readback, before projection.
    // The daemon owns that boundary in routed mode. Both modes must replay
    // exactly one fact for every successful invocation below.
    if !daemon_mode {
        let committed_slow = invocations
            .iter()
            .zip(outputs.iter())
            .find(|(invocation, _)| {
                invocation
                    .subject
                    .starts_with("watchdog-concurrency-committed-slow")
            })
            .expect("committed-slow invocation must be present");
        let committed_payload = stdout_json(committed_slow.1);
        assert_eq!(
            committed_payload["data"]["watchdog"]["committed"], true,
            "committed-slow invocation must report committed:true"
        );
        assert_eq!(
            committed_payload["data"]["watchdog"]["projection_complete"], false,
            "committed-slow invocation must report projection_complete:false"
        );
    }

    // Replay the canonical log once, after all eight processes have exited,
    // and check the durability invariant against every marker subject.
    let replay = room.room_json();

    for invocation in &invocations {
        let count = open_handoff_subject_count(&replay, &invocation.subject);
        match invocation.expectation {
            Expectation::UncommittedTimeout => {
                assert_eq!(
                    count, 0,
                    "uncommitted-timeout subject {} must not land any fact (silent drop invariant)",
                    invocation.subject
                );
            }
            Expectation::Success => {
                assert_eq!(
                    count, 1,
                    "success-reporting subject {} must land EXACTLY ONE fact (no drop, no duplicate)",
                    invocation.subject
                );
            }
        }
    }
}
