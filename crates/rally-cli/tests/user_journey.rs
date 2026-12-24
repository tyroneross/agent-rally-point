// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

use rally_time::TimestampExt as _;
#[path = "../../test-support/temp_root.rs"]
mod temp_root;

use temp_root::TempRoot;

use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod common;
use common::test_git_fixture::fixture_git;

/// Serializes the heavy `rally run` managed-session tests against each other.
/// Each spawns subprocesses that write session-reservation facts to one SQLite
/// store; running several concurrently compounds write-lock contention past the
/// retry budget — a test-isolation artifact, not a runtime bug (see BACKLOG
/// B-test-flake / B-write-burst-scale). Poison-tolerant so a panicking holder
/// cannot wedge the rest of the suite.
static RALLY_RUN_GUARD: Mutex<()> = Mutex::new(());
fn serialize_rally_run() -> MutexGuard<'static, ()> {
    RALLY_RUN_GUARD.lock().unwrap_or_else(|p| p.into_inner())
}

// ── Daemon-serving mode (BACKLOG S-P3, Chunk D / F4) ─────────────────────────
//
// Gated behind `RALLY_TEST_RALLYD=1`, used by the routed concurrency controls
// below. When set, a rallyd daemon serves the temp room before parallel or
// `rally run` subprocesses launch; each CAS reservation leg
// (`session_facts_with_context_version` + `append_session_fact_if_context`,
// lib.rs:4324) routes over the socket and the daemon's total order serialises
// them. When UNSET the test runs exactly as today (no-daemon default, F2).
//
// This test has NO watchdog-block seams (unlike watchdog_concurrency) — it is a
// pure parallel-launch race. Its core invariant is that N concurrent launches
// reserve N DISTINCT numbered ids. Daemon-serving mode proves the #50 bootstrap
// race is dissolved (no dropped/duplicated reservation) WITHOUT altering that
// assertion, so the fixture is purely additive (start daemon, keep alive, tear
// down) with the assertion logic untouched.

const DAEMON_SIGTERM: i32 = 15;
const DAEMON_SIGKILL: i32 = 9;

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

struct DaemonHandle {
    child: Child,
}

fn start_daemon(cwd: &Path, home: &Path) -> DaemonHandle {
    fs::create_dir_all(cwd.join(".rally")).ok();
    let log =
        fs::File::create(cwd.join(".rally").join("rallyd-serve.log")).expect("create daemon log");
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
            return handle;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let log = fs::read_to_string(cwd.join(".rally").join("rallyd-serve.log")).unwrap_or_default();
    panic!("rally daemon never became ready; serve log:\n{log}");
}

fn maybe_start_daemon(cwd: &Path, home: &Path) -> Option<DaemonHandle> {
    // Only in daemon-serving mode; `?` returns None when the gate env is unset.
    std::env::var_os("RALLY_TEST_RALLYD")?;
    Some(start_daemon(cwd, home))
}

impl Drop for DaemonHandle {
    fn drop(&mut self) {
        // SAFETY: kill(2) on our own spawned child.
        unsafe {
            kill(self.child.id() as i32, DAEMON_SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                _ => {
                    unsafe {
                        kill(self.child.id() as i32, DAEMON_SIGKILL);
                    }
                    let _ = self.child.wait();
                    break;
                }
            }
        }
    }
}

struct Workspace {
    cwd: PathBuf,
    home: PathBuf,
    /// When true, passes RALLY_GLOBAL_INDEX=1 to every command.
    global_index: bool,
    /// When true, passes RALLY_NO_WORKTREE=1 to every command so `rally run`
    /// skips the per-agent worktree provisioning step.  Default = true,
    /// because the bulk of the test corpus uses stub `.git` directories
    /// where `git worktree add` cannot succeed and where the agent-launch
    /// surface is what's being tested, not the isolation.  Tests that
    /// exercise the default-on worktree provisioning use [`real_repo`]
    /// instead.
    suppress_worktree: bool,
    _roots: Vec<TempRoot>,
}

impl Workspace {
    fn observable_tmux_stub(&self) -> String {
        let path = self.home.join("observable-tmux");
        fs::write(&path, "#!/bin/sh\ncase \"$1\" in\n display-message) printf '%s\\t%s\\t%s\\t%s\\t%s\\t%s\\t%s\\t%s\\n' '%1' '101' '202' '/tmp/rally-test.sock' '0' '0' '0' '0' ;;\n capture-pane) cat \"$0.screen\" ;;\n kill-session) touch \"$0.stopped\" ;;\n list-panes) if [ -f \"$0.stopped\" ]; then echo 'no server running' >&2; exit 1; fi ;;\nesac\nexit 0\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(path.with_extension("screen"), "❯\n").unwrap();
        path.to_string_lossy().into_owned()
    }

    fn new(name: &str) -> Self {
        let (cwd, cwd_guard) = temp_path(&format!("{name}-cwd"));
        let (home, home_guard) = temp_path(&format!("{name}-home"));
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(cwd.join(".git")).unwrap();
        Self {
            cwd,
            home,
            global_index: false,
            suppress_worktree: true,
            _roots: vec![cwd_guard, home_guard],
        }
    }

    fn new_with_home(name: &str, home: &Path) -> Self {
        let (cwd, cwd_guard) = temp_path(&format!("{name}-cwd"));
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(home).unwrap();
        fs::create_dir_all(cwd.join(".git")).unwrap();
        Self {
            cwd,
            home: home.to_path_buf(),
            global_index: false,
            suppress_worktree: true,
            _roots: vec![cwd_guard],
        }
    }

    /// Enable RALLY_GLOBAL_INDEX=1 for all commands run through this workspace.
    fn with_global_index(mut self) -> Self {
        self.global_index = true;
        self
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.output(args);
        assert!(
            output.status.success(),
            "stderr: {}\nstdout: {}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn json_with_session(&self, session_id: &str, args: &[&str]) -> Value {
        self.json_with_session_mode(session_id, None, args)
    }

    fn json_with_session_mode(
        &self,
        session_id: &str,
        managed_mode: Option<&str>,
        args: &[&str],
    ) -> Value {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rally"));
        cmd.current_dir(&self.cwd)
            .env("HOME", &self.home)
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITHUB_RUN_ID")
            .env("RALLY_DAEMON_AUTOSTART", "0")
            .env_remove("RALLY_MANAGED_SESSION_MODE")
            .env("RALLY_SESSION_ID", session_id);
        if let Some(mode) = managed_mode {
            cmd.env("RALLY_MANAGED_SESSION_MODE", mode);
        }
        if self.global_index {
            cmd.env("RALLY_GLOBAL_INDEX", "1");
        }
        if self.suppress_worktree {
            cmd.env("RALLY_NO_WORKTREE", "1");
        }
        let output = cmd.args(args).output().unwrap();
        assert!(
            output.status.success(),
            "stderr: {}\nstdout: {}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn json_with_session_close_token(
        &self,
        session_id: &str,
        close_token: &str,
        args: &[&str],
    ) -> Value {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rally"));
        cmd.current_dir(&self.cwd)
            .env("HOME", &self.home)
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITHUB_RUN_ID")
            .env("RALLY_DAEMON_AUTOSTART", "0")
            .env("RALLY_SESSION_ID", session_id)
            .env("RALLY_SESSION_CLOSE_TOKEN", close_token);
        if self.suppress_worktree {
            cmd.env("RALLY_NO_WORKTREE", "1");
        }
        let output = cmd.args(args).output().unwrap();
        assert!(
            output.status.success(),
            "stderr: {}\nstdout: {}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn json_with_status(&self, args: &[&str]) -> (Value, Output) {
        let output = self.output(args);
        let value = serde_json::from_slice(&output.stdout).unwrap();
        (value, output)
    }

    fn json_with_status_and_session(&self, session_id: &str, args: &[&str]) -> (Value, Output) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rally"));
        cmd.current_dir(&self.cwd)
            .env("HOME", &self.home)
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITHUB_RUN_ID")
            .env("RALLY_DAEMON_AUTOSTART", "0")
            .env("RALLY_SESSION_ID", session_id);
        let output = cmd.args(args).output().unwrap();
        let body = if output.stdout.is_empty() {
            &output.stderr
        } else {
            &output.stdout
        };
        let value = serde_json::from_slice(body).unwrap();
        (value, output)
    }

    fn output(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rally"));
        cmd.current_dir(&self.cwd)
            .env("HOME", &self.home)
            .env("RALLY_DAEMON_AUTOSTART", "0")
            // Journeys grade behaviour, not the reaper's wall-clock budget. A
            // loaded host must not defer a reap mid-fixture; reaper_scale
            // grades the budget with its own deterministic steps.
            // The logical clock exists only in debug builds, so this pin does
            // nothing under `cargo test --release`.
            .env("RALLY_TEST_REAP_CLOCK_STEP_MS", "0");
        if self.global_index {
            cmd.env("RALLY_GLOBAL_INDEX", "1");
        }
        if self.suppress_worktree {
            cmd.env("RALLY_NO_WORKTREE", "1");
        }
        cmd.args(args).output().unwrap()
    }

    fn output_without_session(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rally"));
        cmd.current_dir(&self.cwd)
            .env("HOME", &self.home)
            .env_remove("RALLY_SESSION_ID")
            .env_remove("RALLY_AGENT_ID")
            .env_remove("RALLY_TOOL_ID")
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITHUB_RUN_ID")
            .env("RALLY_DAEMON_AUTOSTART", "0");
        if self.suppress_worktree {
            cmd.env("RALLY_NO_WORKTREE", "1");
        }
        cmd.args(args).output().unwrap()
    }
}

fn temp_path(name: &str) -> (PathBuf, TempRoot) {
    let root = TempRoot::new(name);
    (root.path().to_path_buf(), root)
}

fn canonical_fact_rows(cwd: &Path) -> Vec<Value> {
    fs::read_dir(cwd.join(".rally/log"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
        .flat_map(|entry| {
            fs::read_to_string(entry.path())
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
        .collect()
}

fn canonical_fact_count(cwd: &Path, kind: &str, ref_id: &str) -> usize {
    canonical_fact_rows(cwd)
        .into_iter()
        .filter(|row| row["payload"]["kind"] == kind && row["payload"]["ref"] == ref_id)
        .count()
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

/// True when the `git` binary is on PATH; used to skip worktree-isolation
/// tests in stripped CI environments rather than failing them spuriously.
fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn tmux_available() -> bool {
    Command::new("tmux")
        .arg("-V")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// Initialize a real git repository at `root` with one empty commit on
/// `main`.  Used by tests that exercise the default-on worktree
/// provisioning path (which calls real `git worktree add`).
fn init_real_repo(root: &Path) {
    fixture_git(root, &["init", "-q", "-b", "main"]);
    fixture_git(root, &["commit", "--allow-empty", "-q", "-m", "initial"]);
}

/// Build a [`Workspace`] backed by a REAL git repo (not a stub `.git` dir)
/// AND with the worktree-isolation env-var escape OFF, so `rally run`
/// exercises its default-on per-agent worktree provisioning.  This is
/// the harness for the Phase 1b acceptance tests.
fn real_repo_workspace(name: &str) -> Workspace {
    let (cwd, cwd_guard) = temp_path(&format!("{name}-cwd"));
    let (home, home_guard) = temp_path(&format!("{name}-home"));
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&home).unwrap();
    init_real_repo(&cwd);
    Workspace {
        cwd,
        home,
        global_index: false,
        suppress_worktree: false, // default-ON path under test.
        _roots: vec![cwd_guard, home_guard],
    }
}

fn assert_matches_schema(schema_name: &str, value: &Value) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/schemas")
        .join(schema_name);
    let schema: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    validate_schema(&schema, value, "$");
}

fn validate_schema(schema: &Value, value: &Value, path: &str) {
    if let Some(expected) = schema.get("const") {
        assert_eq!(expected, value, "schema const mismatch at {path}");
    }
    if let Some(type_schema) = schema.get("type") {
        assert!(
            type_matches(type_schema, value),
            "schema type mismatch at {path}: {value}"
        );
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
        assert!(
            allowed.iter().any(|candidate| candidate == value),
            "schema enum mismatch at {path}: {value}; allowed={allowed:?}"
        );
    }
    // JSON Schema's `required` constrains objects; a nullable object may
    // validly be null, with its `type` checked independently above.
    if let (Some(required), Some(object)) = (
        schema.get("required").and_then(Value::as_array),
        value.as_object(),
    ) {
        for key in required.iter().filter_map(Value::as_str) {
            assert!(
                object.contains_key(key),
                "schema missing required key {path}.{key}"
            );
        }
    }
    if let (Some(properties), Some(object)) = (
        schema.get("properties").and_then(Value::as_object),
        value.as_object(),
    ) {
        for (key, property_schema) in properties {
            if let Some(child) = object.get(key) {
                validate_schema(property_schema, child, &format!("{path}.{key}"));
            }
        }
    }
    if let (Some(item_schema), Some(array)) = (schema.get("items"), value.as_array()) {
        for (index, child) in array.iter().enumerate() {
            validate_schema(item_schema, child, &format!("{path}[{index}]"));
        }
    }
}

#[test]
fn schema_validator_rejects_invalid_enum() {
    let schema = json!({"enum": ["live", "stale"]});
    let invalid = json!("unknown");
    let rejected = std::panic::catch_unwind(|| validate_schema(&schema, &invalid, "$.state"));
    assert!(
        rejected.is_err(),
        "custom schema validator must enforce enum"
    );
}

#[test]
fn published_fact_schema_covers_runtime_fact_kinds() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/schemas/agent-rally.fact.v1.json");
    let schema: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let published: std::collections::BTreeSet<_> = schema["properties"]["kind"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();

    // f1 (2026-07-09): this list used to hand-type every wire string,
    // including `"backlog-item"` — but `FactKind::BacklogItem` actually
    // serializes to `backlog_item` (`#[serde(rename_all = "snake_case")]`
    // with no per-variant rename on that one variant), and the schema had
    // copied the same wrong string. The oracle passed while encoding the
    // exact drift it exists to catch.
    //
    // `rally-cli` has no `[lib]` target (binary-only crate — see
    // `Cargo.toml`), so this integration test cannot call
    // `serde_json::to_value(&FactKind::BacklogItem)` directly the way a
    // `store.rs` unit test could. Instead we derive that one entry from a
    // REAL round-trip through the compiled binary: post a `backlog-item`
    // fact (the CLI's human-facing `FactKind::parse()` vocabulary, which is
    // intentionally hyphenated for readability and is untouched by this
    // fix) and read back the actual on-disk `kind` string the binary's own
    // serde impl produced — not what we assume it is.
    let workspace = Workspace::new("fact-kind-oracle-roundtrip");
    let posted = workspace.json(&[
        "say",
        "backlog-item",
        "--json",
        "--tool",
        "claude_code:oracle-test",
        "--subject",
        "oracle round-trip fixture",
    ]);
    let backlog_item_wire_kind = posted["data"]["say"]["fact"]["kind"]
        .as_str()
        .expect("`rally say backlog-item` must return a fact with a string kind")
        .to_string();
    assert!(
        published.contains(backlog_item_wire_kind.as_str()),
        "the ACTUAL runtime wire kind {backlog_item_wire_kind:?} (observed via a real \
         `rally say backlog-item` round-trip) is missing from the published schema enum \
         {published:?} — this is exactly the class of drift this test exists to catch"
    );

    // The remaining kinds are either stable (never renamed away from their
    // `#[serde(rename_all = "snake_case")]` default) or `rally`-internal
    // (presence/session/wake/read/receipt/standby/mission/unknown/
    // claim.renewed/claim.expired are RALLY-RECORDS-ONLY — emitted by internal
    // flows, not postable one-to-one via `say`) — kept as a literal list, now
    // with the one drift-prone entry sourced from the runtime round-trip above.
    let runtime: std::collections::BTreeSet<&str> = [
        "claim",
        "claim.renewed",
        "claim.expired",
        "release",
        "blocker",
        "resolve",
        "decision",
        "artifact",
        "handoff",
        "risk",
        "lesson",
        "session",
        "session.closed",
        "wake",
        "presence",
        "read",
        backlog_item_wire_kind.as_str(),
        "receipt",
        "standby",
        "mission",
        "unknown",
    ]
    .into_iter()
    .collect();
    assert_eq!(published, runtime);
}

#[test]
fn sessions_v1_accepts_pre_injectability_payload() {
    let legacy = json!({
        "ok": true,
        "product": "rally",
        "command": "sessions",
        "schema": "agent-rally.command.sessions.v1",
        "data": {
            "sessions": {
                "sessions": [{
                    "session_id": "legacy-session",
                    "name": "legacy",
                    "agent": "claude",
                    "tool": "claude_code:legacy",
                    "backend": "tmux",
                    "cwd": "/tmp/repo",
                    "target": "rally-legacy",
                    "liveness": "live",
                    "liveness_source": "backend_probe"
                }]
            }
        }
    });
    assert_matches_schema("agent-rally.command.sessions.v1.json", &legacy);
}

#[test]
fn replies_schema_covers_missing_and_pending_rows() {
    let workspace = Workspace::new("replies-schema");
    let missing = workspace.json(&["replies", "--ref", "absent", "--json"]);
    assert_matches_schema("agent-rally.command.replies.v1.json", &missing);
    assert_eq!(missing["data"]["replies"]["rows"][0]["found"], false);
    let request = workspace.json(&[
        "say",
        "handoff",
        "--tool",
        "sender",
        "--target",
        "receiver",
        "--subject",
        "pending schema fixture",
        "--deliver",
        "record",
        "--json",
    ]);
    let id = request["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    let pending = workspace.json(&["replies", "--ref", id, "--json"]);
    assert_matches_schema("agent-rally.command.replies.v1.json", &pending);
    assert_eq!(
        pending["data"]["replies"]["rows"][0]["reply"]["state"],
        "pending"
    );
}

fn type_matches(type_schema: &Value, value: &Value) -> bool {
    if let Some(types) = type_schema.as_array() {
        return types.iter().any(|schema| type_matches(schema, value));
    }
    match type_schema.as_str().unwrap() {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => {
            value.as_f64().is_some() || value.as_i64().is_some() || value.as_u64().is_some()
        }
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        other => panic!("unsupported schema type {other}"),
    }
}

#[test]
fn rally_uses_factstr_sqlite_as_the_fact_store() {
    let workspace = Workspace::new("rally-factstr-store");
    fs::create_dir_all(workspace.cwd.join(".rally")).unwrap();
    fs::write(workspace.cwd.join(".rally/room.db"), "legacy projection").unwrap();

    workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "codex",
        "--subject",
        "complete fact",
    ]);
    assert!(workspace.cwd.join(".rally/facts.db").exists());
    assert!(!workspace.cwd.join(".rally/facts.jsonl").exists());
    assert!(!workspace.cwd.join(".rally/room.db").exists());

    let room = workspace.json(&["room", "--json"]);
    assert_eq!(room["ok"], true);
    // Component B: say auto-registers presence (1) + lead (2) + artifact (3).
    assert_eq!(room["data"]["room"]["max_seq"], 3);
}

#[test]
fn rally_agent_enters_room_checks_work_and_says_artifact() {
    let workspace = Workspace::new("rally-room");

    let claim = workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "claude",
        "--path",
        "src/room.rs",
        "--subject",
        "shape room projection",
    ]);
    assert_eq!(claim["schema"], "agent-rally.command.say.v1");
    assert_matches_schema("agent-rally.command.say.v1.json", &claim);
    assert_matches_schema("agent-rally.fact.v1.json", &claim["data"]["say"]["fact"]);
    let claim_id = claim["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    workspace.json(&[
        "say",
        "decision",
        "--json",
        "--tool",
        "pi",
        "--subject",
        "Rally uses enter/say/room/check",
        "--path",
        "src/room.rs",
    ]);

    let enter = workspace.json_with_session(
        "codex-main",
        &[
            "enter",
            "--json",
            "--tool",
            "codex",
            "--session-id",
            "codex-main",
            "--path",
            "src/room.rs",
        ],
    );
    assert_eq!(enter["schema"], "agent-rally.command.enter.v1");
    assert_matches_schema("agent-rally.command.enter.v1.json", &enter);
    assert_eq!(enter["data"]["enter"]["cursor"]["before"], 0);
    // Component B: say claim (claude) wrote presence(1)+lead(2)+claim(3);
    // say decision (pi) wrote presence(4)+decision(5). codex enter writes
    // presence(6) via ensure_presence (lead already set by claude), then the
    // f4-widened fleet check writes an `unmanaged-agent` risk(7) because
    // `codex` has no active managed-session record. cursor_after is set to
    // post-presence max_seq=7 so codex's own presence + risk facts are
    // excluded from "new peer content" on the next enter.
    assert_eq!(enter["data"]["enter"]["cursor"]["after"], 7);
    assert_eq!(enter["data"]["enter"]["cursor"]["advanced"], true);
    assert!(
        enter["data"]["enter"]["entry"]["do_not"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["event_id"] == claim_id)
    );
    assert!(
        enter["data"]["enter"]["entry"]["know"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["subject"] == "Rally uses enter/say/room/check")
    );
    let enter_again = workspace.json_with_session(
        "codex-main",
        &[
            "enter",
            "--json",
            "--tool",
            "codex",
            "--session-id",
            "codex-main",
            "--path",
            "src/room.rs",
        ],
    );
    // Same-session re-entry writes no duplicate warning. The prior read
    // checkpoint is seq 8, so the new snapshot advances from 7 to 8 and the
    // next checkpoint records content_max_seq=8 without counting itself.
    assert_eq!(enter_again["data"]["enter"]["cursor"]["before"], 7);
    assert_eq!(enter_again["data"]["enter"]["cursor"]["after"], 8);
    assert_eq!(enter_again["data"]["enter"]["cursor"]["advanced"], true);

    let (check, check_output) = workspace.json_with_status(&[
        "check",
        "before-write",
        "--json",
        "--tool",
        "codex",
        "--path",
        "src/room.rs",
        "--strict",
    ]);
    assert_eq!(check_output.status.code(), Some(4));
    assert_eq!(check["schema"], "agent-rally.command.check.v1");
    assert_matches_schema("agent-rally.command.check.v1.json", &check);
    assert_eq!(check["data"]["check"]["allow"], false);
    assert!(
        check["data"]["check"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["code"] == "claimed-path")
    );

    workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "claude",
        "--subject",
        "room projection implemented",
        "--uri",
        "src/room.rs",
        "--evidence",
        "cargo test -p rally-cli rally_agent_enters_room_checks_work_and_says_artifact",
    ]);
    let room = workspace.json(&["room", "--json"]);
    assert!(!workspace.cwd.join("HANDOFF.md").exists());
    assert_eq!(room["schema"], "agent-rally.command.room.v1");
    assert_matches_schema("agent-rally.command.room.v1.json", &room);
    assert_eq!(
        room["data"]["room"]["active_claims"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // At least 2 decisions: the original "Rally uses enter/say/room/check"
    // plus the "role:lead" decision written by `enter` (Component A).
    assert!(
        room["data"]["room"]["current_decisions"]
            .as_array()
            .unwrap()
            .len()
            >= 2
    );
    assert_eq!(
        room["data"]["room"]["recent_artifacts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(workspace.cwd.join(".rally/facts.db").exists());
    assert!(workspace.cwd.join(".rally/cursors.json").exists());
}

#[test]
fn rally_is_not_a_command_fallback() {
    let workspace = Workspace::new("rally-no-fallback");
    let help = workspace.output(&["--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("rally enter --tool <tool>"));
    assert!(String::from_utf8_lossy(&help.stdout).contains("rally next --tool <tool>"));

    for command in ["run", "inject", "attach", "capture", "stop"] {
        let output = workspace.output(&[command, "--help"]);
        assert!(
            output.status.success(),
            "{command} --help failed\nstderr: {}\nstdout: {}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
    }

    let output = workspace.output(&["context", "--json", "--tool", "codex"]);
    assert!(!output.status.success());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["ok"], false);
    assert_eq!(error["product"], "rally");
    assert_eq!(error["exit_code"], 2);
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("unknown Rally command context")
    );

    let missing_value = workspace.output(&["next", "--tool", "--json"]);
    assert!(!missing_value.status.success());
    let error: Value = serde_json::from_slice(&missing_value.stderr).unwrap();
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("`--tool` requires an argument")
    );
}

#[test]
fn rally_before_write_matches_directory_scopes() {
    let workspace = Workspace::new("rally-path-scope");

    workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "claude",
        "--path",
        "src",
        "--subject",
        "own source tree",
    ]);

    let (check, output) = workspace.json_with_status(&[
        "check",
        "before-write",
        "--json",
        "--tool",
        "codex",
        "--path",
        "./src/lib.rs",
        "--strict",
    ]);
    assert_eq!(output.status.code(), Some(4));
    assert_eq!(check["data"]["check"]["allow"], false);
    assert!(
        check["data"]["check"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["code"] == "claimed-path")
    );

    let (parent_dir_check, parent_dir_output) = workspace.json_with_status(&[
        "check",
        "before-write",
        "--json",
        "--tool",
        "codex",
        "--path",
        "other/../src/lib.rs",
        "--strict",
    ]);
    assert_eq!(parent_dir_output.status.code(), Some(4));
    assert_eq!(parent_dir_check["data"]["check"]["allow"], false);

    let absolute = workspace.cwd.join("src/lib.rs");
    let (absolute_check, absolute_output) = workspace.json_with_status(&[
        "check",
        "before-write",
        "--json",
        "--tool",
        "codex",
        "--path",
        absolute.to_str().unwrap(),
        "--strict",
    ]);
    assert_eq!(absolute_output.status.code(), Some(4));
    assert_eq!(absolute_check["data"]["check"]["allow"], false);

    let room = workspace.json(&["room", "--json", "--path", "src/lib.rs"]);
    assert_eq!(
        room["data"]["room"]["active_claims"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn rally_next_finds_useful_work_while_waiting() {
    let workspace = Workspace::new("rally-next-useful");
    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "codex",
        "--target",
        "claude_code",
        "--subject",
        "need review",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    let artifact = workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "claude_code",
        "--subject",
        "review notes ready",
        "--uri",
        "docs/notes.md",
        "--evidence",
        "notes captured",
    ]);
    let artifact_id = artifact["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap();

    let next = workspace.json(&["next", "--json", "--tool", "codex", "--limit", "4"]);
    assert_eq!(next["schema"], "agent-rally.command.next.v1");
    assert_matches_schema("agent-rally.command.next.v1.json", &next);
    assert_eq!(next["data"]["next"]["mode"], "useful_while_waiting");
    assert_eq!(next["data"]["next"]["action"], "review_artifact");
    assert_eq!(next["data"]["next"]["actionable"], true);
    assert_eq!(next["data"]["next"]["requires_human"], false);
    assert_eq!(next["data"]["next"]["stop_reason"], Value::Null);
    assert_eq!(next["data"]["next"]["target_event_id"], artifact_id);
    assert!(
        next["data"]["next"]["suggested_claims"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["scope"] == "file:docs/notes.md")
    );
    assert!(
        next["data"]["next"]["suggested_commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item
                .as_str()
                .unwrap()
                .contains("rally say resolve --tool codex --ref"))
    );
    assert_eq!(next["data"]["next"]["completion"]["record_kind"], "resolve");
    assert_eq!(next["data"]["next"]["completion"]["rerun_next"], true);
    assert!(
        next["data"]["next"]["waiting_on"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["event_id"] == handoff_id)
    );
    assert!(
        next["data"]["next"]["alternatives"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["action"] == "clarify_handoff")
    );

    workspace.json(&[
        "say",
        "resolve",
        "--json",
        "--tool",
        "codex",
        "--ref",
        artifact_id,
        "--subject",
        "reviewed artifact",
        "--evidence",
        "notes checked",
    ]);
    let room = workspace.json(&["room", "--json"]);
    assert!(
        !room["data"]["room"]["unconsumed_artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["event_id"] == artifact_id),
        "artifact review resolve should consume the reviewed artifact"
    );
}

#[test]
fn rally_next_prioritizes_targeted_ack_artifact_over_stale_handoff() {
    let workspace = Workspace::new("rally-next-targeted-ack-artifact");
    let artifact = workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "claude_code",
        "--target",
        "codex",
        "--subject",
        "message",
        "--evidence",
        r#"{"requires_ack":true,"payload":{"summary":"review branch"}}"#,
    ]);
    let artifact_id = artifact["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap();
    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "claude_code",
        "--target",
        "codex",
        "--subject",
        "newer handoff",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    let next = workspace.json(&["next", "--json", "--tool", "codex", "--limit", "4"]);
    assert_eq!(next["schema"], "agent-rally.command.next.v1");
    assert_matches_schema("agent-rally.command.next.v1.json", &next);
    assert_eq!(next["data"]["next"]["action"], "review_artifact");
    assert_eq!(
        next["data"]["next"]["reason"],
        "targeted_peer_artifact_requires_ack"
    );
    assert_eq!(next["data"]["next"]["target_event_id"], artifact_id);
    assert!(
        next["data"]["next"]["alternatives"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["action"] == "respond_to_handoff"
                && item["target_event_id"] == handoff_id),
        "newer handoff should stay visible as an alternative"
    );
}

#[test]
fn rally_artifact_ref_consumes_targeted_handoff_only_from_target_tool() {
    // intent: a target-authored artifact that references a handoff via --ref
    // should close that handoff (drop it from room.open_handoffs and next).
    // Evidence from non-target tools must not ACK/complete someone else's
    // targeted handoff. Blockers still require resolve, and claims still
    // require release — artifact --ref is not a universal closer.
    let workspace = Workspace::new("rally-artifact-closes-handoff");

    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "codex",
        "--target",
        "claude_code",
        "--subject",
        "needs work",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    let blocker = workspace.json(&[
        "say",
        "blocker",
        "--json",
        "--tool",
        "codex",
        "--subject",
        "broken pipeline",
    ]);
    let blocker_id = blocker["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    let claim = workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "codex",
        "--subject",
        "owning the rewrite",
        "--path",
        "src/lib.rs",
    ]);
    let claim_id = claim["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    // Pre-condition: handoff is open before any artifact references it.
    let room_before = workspace.json(&["room", "--json"]);
    assert!(
        room_before["data"]["room"]["open_handoffs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["event_id"] == handoff_id),
        "handoff should be open before artifact references it"
    );

    // Non-target commentary/evidence that references the targeted handoff does
    // not close it.
    workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "codex:monitor",
        "--subject",
        "transport observation",
        "--ref",
        handoff_id,
        "--evidence",
        "delivered but not acked",
    ]);
    let room_after_monitor_artifact = workspace.json(&["room", "--json"]);
    assert!(
        room_after_monitor_artifact["data"]["room"]["open_handoffs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["event_id"] == handoff_id),
        "non-target artifact --ref must not close a targeted handoff"
    );

    // A wrong-tool resolve is rejected before it can write a bogus closeout.
    let wrong_resolve = workspace.output(&[
        "say",
        "resolve",
        "--json",
        "--tool",
        "codex:monitor",
        "--ref",
        handoff_id,
        "--subject",
        "wrong target resolve",
    ]);
    assert!(
        !wrong_resolve.status.success(),
        "wrong-tool resolve must fail"
    );
    let wrong_resolve_text = format!(
        "{}{}",
        String::from_utf8_lossy(&wrong_resolve.stdout),
        String::from_utf8_lossy(&wrong_resolve.stderr)
    );
    assert!(
        wrong_resolve_text.contains("targeted to claude_code"),
        "wrong-tool resolve should explain target mismatch; got {wrong_resolve_text}"
    );
    let room_after_wrong_resolve = workspace.json(&["room", "--json"]);
    assert!(
        room_after_wrong_resolve["data"]["room"]["open_handoffs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["event_id"] == handoff_id),
        "rejected wrong-tool resolve must not close a targeted handoff"
    );

    // Target-authored artifact references each fact via --ref. Only the
    // handoff should close.
    workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "claude_code",
        "--subject",
        "delivered work",
        "--ref",
        handoff_id,
        "--uri",
        "docs/done.md",
        "--evidence",
        "cargo test",
    ]);
    workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "claude_code",
        "--subject",
        "blocker artifact attempt",
        "--ref",
        blocker_id,
        "--evidence",
        "cargo test",
    ]);
    workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "claude_code",
        "--subject",
        "claim artifact attempt",
        "--ref",
        claim_id,
        "--evidence",
        "cargo test",
    ]);

    let room_after = workspace.json(&["room", "--json"]);
    let open_handoffs = room_after["data"]["room"]["open_handoffs"]
        .as_array()
        .unwrap();
    assert!(
        !open_handoffs.iter().any(|f| f["event_id"] == handoff_id),
        "artifact --ref <handoff> should close the handoff"
    );

    // Blockers and claims must NOT be closed by an artifact --ref.
    let active_blockers = room_after["data"]["room"]["active_blockers"]
        .as_array()
        .unwrap();
    assert!(
        active_blockers.iter().any(|f| f["event_id"] == blocker_id),
        "artifact --ref must not close a blocker (only resolve does)"
    );
    let active_claims = room_after["data"]["room"]["active_claims"]
        .as_array()
        .unwrap();
    assert!(
        active_claims.iter().any(|f| f["event_id"] == claim_id),
        "artifact --ref must not close a claim (only release does)"
    );

    // The consumed handoff should also disappear from `next`'s waiting_on.
    let next = workspace.json(&["next", "--json", "--tool", "claude_code"]);
    assert!(
        !next["data"]["next"]["waiting_on"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["event_id"] == handoff_id),
        "closed handoff should not appear in next.waiting_on"
    );
}

#[test]
fn rally_resolve_closes_risks_in_room_projection() {
    let workspace = Workspace::new("rally-resolve-risks");

    let risk = workspace.json(&[
        "say",
        "risk",
        "--json",
        "--tool",
        "claude_code",
        "--subject",
        "help path is broken",
        "--severity",
        "high",
    ]);
    let risk_id = risk["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    let room_before = workspace.json(&["room", "--json"]);
    assert!(
        room_before["data"]["room"]["current_risks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["event_id"] == risk_id),
        "unresolved risk should be current"
    );

    workspace.json(&[
        "say",
        "resolve",
        "--json",
        "--tool",
        "codex",
        "--ref",
        risk_id,
        "--subject",
        "risk fixed",
    ]);

    let room_after = workspace.json(&["room", "--json"]);
    assert!(
        !room_after["data"]["room"]["current_risks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["event_id"] == risk_id),
        "resolved risk should not remain current"
    );
}

#[test]
fn rally_next_waits_only_when_no_useful_work_exists() {
    let workspace = Workspace::new("rally-next-wait");
    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "codex",
        "--target",
        "claude_code",
        "--subject",
        "review requested",
        "--summary",
        "Claude has enough context to review the clean rewrite.",
        "--evidence",
        "cargo test -p rally-cli",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    let next = workspace.json(&["next", "--json", "--tool", "codex"]);
    assert_matches_schema("agent-rally.command.next.v1.json", &next);
    assert_eq!(next["data"]["next"]["mode"], "waiting");
    assert_eq!(next["data"]["next"]["action"], "wait");
    assert_eq!(next["data"]["next"]["actionable"], false);
    assert_eq!(
        next["data"]["next"]["stop_reason"],
        "waiting_on_peer_with_no_useful_alternate_work"
    );
    assert!(
        next["data"]["next"]["suggested_claims"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        next["data"]["next"]["suggested_commands"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(next["data"]["next"]["completion"]["record_kind"], "none");
    assert_eq!(next["data"]["next"]["completion"]["rerun_next"], false);
    assert!(
        next["data"]["next"]["source_event_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str() == Some(handoff_id))
    );
    assert!(
        next["data"]["next"]["alternatives"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn rally_backlog_plan_status_is_actionable_for_target() {
    let workspace = Workspace::new("rally-backlog-plan-status");

    workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "claude_code",
        "--path",
        "docs/ORCHESTRATION.md",
        "--subject",
        "peer owns implementation surface",
    ]);

    let added = workspace.json(&[
        "backlog",
        "add",
        "--tool",
        "claude_code",
        "--id",
        "arp-plan",
        "--intent",
        "publish the ARP lane plan and timeline",
        "--target",
        "codex",
        "--status",
        "planned",
        "--expected-by",
        "noon",
        "--owns",
        "docs/ORCHESTRATION.md",
        "--json",
    ]);
    assert_eq!(added["data"]["backlog"]["items"][0]["target"], "codex");
    assert_eq!(added["data"]["backlog"]["items"][0]["expected_by"], "noon");
    assert_eq!(added["data"]["backlog"]["items"][0]["status"], "planned");

    let next = workspace.json(&["next", "--json", "--tool", "codex", "--limit", "3"]);
    assert_matches_schema("agent-rally.command.next.v1.json", &next);
    assert_eq!(next["data"]["next"]["action"], "update_plan_status");
    assert_eq!(
        next["data"]["next"]["reason"],
        "targeted_backlog_plan_needs_status"
    );
    assert_eq!(next["data"]["next"]["fact"]["kind"], "backlog_item");
    assert!(
        next["data"]["next"]["suggested_commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|command| command
                .as_str()
                .unwrap()
                .contains("rally backlog update --tool codex --id arp-plan"))
    );
    assert!(
        next["data"]["next"]["suggested_claims"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        next["data"]["next"]["suggested_commands"]
            .as_array()
            .unwrap()
            .iter()
            .all(|command| !command.as_str().unwrap().contains("before-write"))
    );

    let updated = workspace.json(&[
        "backlog",
        "update",
        "--tool",
        "codex",
        "--id",
        "arp-plan",
        "--status",
        "in_progress",
        "--expected-by",
        "next checkpoint",
        "--json",
    ]);
    assert_eq!(
        updated["data"]["backlog"]["items"][0]["status"],
        "in_progress"
    );
    assert_eq!(
        updated["data"]["backlog"]["items"][0]["target"], "codex",
        "status updates must preserve the assigned owner"
    );
    assert_eq!(
        updated["data"]["backlog"]["items"][0]["expected_by"],
        "next checkpoint"
    );

    let after_update = workspace.json(&["next", "--json", "--tool", "codex", "--limit", "3"]);
    assert_ne!(
        after_update["data"]["next"]["action"], "update_plan_status",
        "in_progress status should clear the immediate status-update obligation"
    );
}

#[test]
fn rally_entry_and_handoff_split_response_and_work_buckets() {
    let workspace = Workspace::new("rally-entry-buckets");
    workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "codex",
        "--path",
        "src/owned.rs",
        "--subject",
        "codex active work",
    ]);
    workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "claude_code",
        "--path",
        "src/other.rs",
        "--subject",
        "claude owns other work",
    ]);
    workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "pi",
        "--target",
        "codex",
        "--subject",
        "codex should review",
    ]);

    let enter = workspace.json(&["enter", "--json", "--tool", "codex"]);
    let do_items = enter["data"]["enter"]["entry"]["do"].as_array().unwrap();
    let respond_to = enter["data"]["enter"]["entry"]["respond_to"]
        .as_array()
        .unwrap();
    assert!(
        respond_to
            .iter()
            .all(|item| item["reason"] == "respond_to_handoff")
    );
    assert!(
        do_items
            .iter()
            .any(|item| item["reason"] == "respond_to_handoff")
    );
    assert!(
        do_items
            .iter()
            .any(|item| item["reason"] == "continue_or_release_claim")
    );
    assert!(do_items.len() > respond_to.len());

    let room = workspace.json(&["room", "--json", "--tool", "codex"]);
    let active_claims = room["data"]["room"]["active_claims"].as_array().unwrap();
    assert!(
        active_claims
            .iter()
            .any(|claim| claim["subject"] == "codex active work")
    );
    assert!(
        !active_claims
            .iter()
            .any(|claim| claim["subject"] == "claude owns other work")
    );
}

#[test]
fn rally_runs_and_injects_managed_tmux_sessions() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-run-tmux");
    let tmux_stub = workspace.observable_tmux_stub();
    let _daemon = maybe_start_daemon(&workspace.cwd, &workspace.home);

    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "reviewer",
        "--backend",
        "tmux",
        "--tmux-bin",
        &tmux_stub,
    ]);
    assert_eq!(run["schema"], "agent-rally.command.run.v1");
    assert_matches_schema("agent-rally.command.run.v1.json", &run);
    assert_eq!(run["data"]["run"]["session"]["name"], "reviewer-01");
    assert_eq!(
        run["data"]["run"]["session"]["session_id"],
        "claude-reviewer-01"
    );
    assert_eq!(run["data"]["run"]["session"]["agent"], "claude");
    assert_eq!(
        run["data"]["run"]["session"]["tool"],
        "claude_code:reviewer-01"
    );
    assert_eq!(run["data"]["run"]["session"]["backend"], "tmux");
    assert_eq!(
        run["data"]["run"]["session"]["target"],
        "rally-claude-reviewer-01"
    );
    assert!(
        run["data"]["run"]["commands"]["start"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|command| command.as_array().into_iter().flatten())
            .any(|arg| arg.as_str().unwrap().contains("claude"))
    );

    let sessions = workspace.json(&["sessions", "--json"]);
    assert_eq!(sessions["schema"], "agent-rally.command.sessions.v1");
    assert_matches_schema("agent-rally.command.sessions.v1.json", &sessions);
    assert_eq!(
        sessions["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        sessions["data"]["sessions"]["sessions"][0]["name"],
        "reviewer-01"
    );
    assert!(!workspace.cwd.join(".rally/sessions.json").exists());
    let room = workspace.json(&["room", "--json"]);
    assert_eq!(room["data"]["room"]["max_seq"], 2);

    let inject = workspace.json(&[
        "inject",
        "reviewer-01",
        "--json",
        "--text",
        "hello from rally",
        "--tmux-bin",
        &tmux_stub,
    ]);
    assert_eq!(inject["schema"], "agent-rally.command.inject.v1");
    assert_matches_schema("agent-rally.command.inject.v1.json", &inject);
    assert_eq!(inject["data"]["inject"]["session"]["name"], "reviewer-01");
    // The pre-wait injectability diagnosis is a ledger_agent-path field:
    // managed sessions reaching the inject arm are Live/Unknown by
    // construction, so the key must be ABSENT (serde skip), not null.
    assert!(
        inject["data"]["inject"]
            .get("target_injectability")
            .is_none(),
        "target_injectability must be omitted on the managed_session path",
    );
    // Clear and framed paste share one tmux queue entry.
    let cmds = inject["data"]["inject"]["commands"].as_array().unwrap();
    assert_eq!(cmds.len(), 1, "one clear+paste+submit command");
    let second: Vec<&str> = cmds[0]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert!(second.contains(&"-H"), "framed write uses hex send-keys");
    // The decoded hex frame must end in a submit CR (0x0d) right after the
    // bracketed-paste close marker (`~` == 0x7e).
    let hex_start = second.iter().position(|a| *a == "-H").unwrap() + 1;
    let frame: Vec<u8> = second[hex_start..]
        .iter()
        .map(|t| u8::from_str_radix(t, 16).unwrap())
        .collect();
    assert_eq!(
        *frame.last().unwrap(),
        0x0d,
        "frame submits with trailing CR"
    );
    assert_eq!(
        frame[frame.len() - 2],
        0x7e,
        "CR sits after the close marker"
    );
    // No legacy paste-buffer / separate Enter survives anywhere in the plan.
    for c in cmds {
        let toks: Vec<&str> = c
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        assert!(!toks.contains(&"paste-buffer") && !toks.contains(&"Enter"));
    }

    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "codex",
        "--target",
        "claude_code:reviewer-01",
        "--subject",
        "managed session handoff",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    // R9-readback: do NOT pre-resolve the handoff here — the thread below is the
    // sole resolver.  A double-resolve of the same ref is now correctly blocked by
    // the R9 state-transition check (the handoff would no longer be in open_handoffs).
    let resolver_cwd = workspace.cwd.clone();
    let resolver_home = workspace.home.clone();
    let resolver_handoff = handoff_id.to_string();
    let resolver = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        let wrong_tool = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&resolver_cwd)
            .env("HOME", &resolver_home)
            .args([
                "say",
                "artifact",
                "--json",
                "--tool",
                "codex:other",
                "--ref",
                resolver_handoff.as_str(),
                "--subject",
                "wrong tool must not acknowledge managed handoff",
            ])
            .output()
            .unwrap();
        assert!(
            wrong_tool.status.success(),
            "wrong-tool filtering fixture failed to append: stderr={} stdout={}",
            String::from_utf8_lossy(&wrong_tool.stderr),
            String::from_utf8_lossy(&wrong_tool.stdout)
        );
        let output = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&resolver_cwd)
            .env("HOME", &resolver_home)
            .args([
                "say",
                "resolve",
                "--json",
                "--tool",
                "claude_code:reviewer-01",
                "--ref",
                resolver_handoff.as_str(),
                "--subject",
                "managed session handoff resolved after inject",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr: {}\nstdout: {}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
    });
    let acked = workspace.json(&[
        "inject",
        "reviewer-01",
        "--json",
        "--handoff",
        handoff_id,
        "--require-ack",
        "--timeout-seconds",
        "3",
        "--tmux-bin",
        &tmux_stub,
    ]);
    resolver.join().unwrap();
    assert_eq!(acked["data"]["inject"]["ack"]["resolved"], true);
    assert_eq!(acked["data"]["inject"]["ack"]["received"], true);
    assert_eq!(acked["data"]["inject"]["ack_state"], "acked");
    assert_eq!(acked["data"]["inject"]["verified_received"], true);
    assert_eq!(
        acked["data"]["inject"]["ack"]["tool"],
        "claude_code:reviewer-01"
    );
    assert_eq!(
        acked["data"]["inject"]["ack"]["subject"],
        "managed session handoff resolved after inject"
    );
    assert_eq!(
        canonical_fact_count(&workspace.cwd, "resolve", handoff_id),
        1,
        "concurrent ACK must append exactly one target-authored close"
    );

    // Simulate a cleared terminal to check the empty capture fallback.
    fs::write(Path::new(&tmux_stub).with_extension("screen"), "").unwrap();
    let capture = workspace.json(&[
        "capture",
        "reviewer-01",
        "--json",
        "--lines",
        "20",
        "--tmux-bin",
        &tmux_stub,
    ]);
    assert_eq!(capture["schema"], "agent-rally.command.session-action.v1");
    assert_matches_schema("agent-rally.command.session-action.v1.json", &capture);
    assert_eq!(capture["data"]["capture"]["action"], "capture");
    assert_eq!(capture["data"]["capture"]["output"], "");
    let capture_text = workspace.output(&[
        "capture",
        "reviewer-01",
        "--lines",
        "20",
        "--tmux-bin",
        &tmux_stub,
    ]);
    assert!(capture_text.status.success());
    assert_eq!(
        String::from_utf8_lossy(&capture_text.stdout).trim(),
        "capture session=claude-reviewer-01"
    );

    let attach = workspace.json(&[
        "attach",
        "reviewer-01",
        "--json",
        "--dry-run",
        "--tmux-bin",
        &tmux_stub,
    ]);
    assert_eq!(attach["schema"], "agent-rally.command.session-action.v1");
    assert_matches_schema("agent-rally.command.session-action.v1.json", &attach);
    assert_eq!(attach["data"]["attach"]["commands"][0][1], "attach");

    let dry_run = workspace.json(&[
        "run",
        "codex",
        "--json",
        "--name",
        "builder",
        "--backend",
        "tmux",
        "--dry-run",
    ]);
    assert_eq!(dry_run["data"]["run"]["mode"], "dry-run");
    let sessions = workspace.json(&["sessions", "--json"]);
    assert_eq!(
        sessions["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let stop = workspace.json(&["stop", "reviewer-01", "--json", "--tmux-bin", &tmux_stub]);
    assert_eq!(stop["schema"], "agent-rally.command.session-action.v1");
    assert_matches_schema("agent-rally.command.session-action.v1.json", &stop);
    assert_eq!(stop["data"]["stop"]["action"], "stop");
    let sessions = workspace.json(&["sessions", "--json"]);
    assert_eq!(
        sessions["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(!workspace.cwd.join(".rally/sessions.json").exists());
}

#[test]
fn rally_run_agy_aliases_use_canonical_identity_in_dry_run() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-run-agy-aliases");

    for alias in ["agy", "antigravity"] {
        let dry_run = workspace.json(&[
            "run",
            alias,
            "--json",
            "--name",
            "lane",
            "--backend",
            "tmux",
            "--dry-run",
        ]);
        assert_eq!(dry_run["schema"], "agent-rally.command.run.v1");
        assert_eq!(dry_run["data"]["run"]["mode"], "dry-run");
        assert_eq!(dry_run["data"]["run"]["session"]["agent"], "antigravity");
        assert_eq!(
            dry_run["data"]["run"]["session"]["session_id"],
            "antigravity-lane-01"
        );
        assert_eq!(
            dry_run["data"]["run"]["session"]["tool"],
            "antigravity:lane-01"
        );
    }
}

#[test]
fn rally_adopt_agy_aliases_use_canonical_identity() {
    for alias in ["agy", "antigravity"] {
        let workspace = Workspace::new(alias);
        let adopted = workspace.json(&[
            "adopt", "lane", "--tmux", "existing", "--agent", alias, "--json",
        ]);
        let session = &adopted["data"]["adopt"]["session"];
        assert_eq!(session["agent"], "antigravity");
        assert_eq!(session["tool"], "antigravity:lane-01");
        assert_eq!(session["target"], "existing");
    }
}

#[test]
fn rally_stop_tombstones_session_when_backend_stop_fails() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-stop-stale-target");

    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "stoppable",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap();
    let tool = run["data"]["run"]["session"]["tool"].as_str().unwrap();
    let claim = workspace.json_with_session_mode(
        session_id,
        Some("persistent"),
        &[
            "say",
            "claim",
            "--json",
            "--tool",
            tool,
            "--subject",
            "managed session claim",
            "--path",
            "src/managed.rs",
        ],
    );
    assert_eq!(
        claim["data"]["say"]["fact"]["from_session_id"],
        format!("sess:managed:{session_id}#live")
    );
    let claim_id = claim["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    let stop = workspace.json(&["stop", session_id, "--json", "--tmux-bin", "/usr/bin/false"]);
    assert_eq!(stop["schema"], "agent-rally.command.session-action.v1");
    assert_eq!(stop["data"]["stop"]["session"]["session_id"], session_id);

    let sessions = workspace.json(&["sessions", "--json", "--tmux-bin", "/usr/bin/true"]);
    assert_eq!(
        sessions["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "explicit stop must tombstone the session even when backend stop fails"
    );
    let room = workspace.json(&["room", "--json"]);
    assert!(
        room["data"]["room"]["active_claims"]
            .as_array()
            .unwrap()
            .iter()
            .any(|claim| claim["event_id"] == claim_id),
        "a worker that may still be running keeps its claim: {room:#}"
    );
}

#[test]
fn stale_managed_session_projects_reaps_and_blocks_inject() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-stale-session-projection");
    let fake_tmux = workspace.cwd.join("fake-tmux-stale.sh");
    write_executable(
        &fake_tmux,
        r#"#!/bin/sh
case "$1" in
  new-session) exit 0 ;;
  list-panes) echo "no server running on /tmp/rally-test" >&2; exit 1 ;;
  kill-session) echo "can't find session: $3" >&2; exit 1 ;;
  *) exit 0 ;;
esac
"#,
    );
    let fake_tmux = fake_tmux.to_string_lossy().to_string();

    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "stale",
        "--backend",
        "tmux",
        "--tmux-bin",
        &fake_tmux,
    ]);
    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let name = run["data"]["run"]["session"]["name"]
        .as_str()
        .unwrap()
        .to_string();

    let sessions = workspace.json(&["sessions", "--json", "--tmux-bin", &fake_tmux]);
    let rows = sessions["data"]["sessions"]["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["session_id"], session_id);
    assert_eq!(rows[0]["liveness"], "stale");
    assert_eq!(rows[0]["liveness_source"], "backend_probe");

    let inject = workspace.output(&[
        "inject",
        &name,
        "--json",
        "--text",
        "must not route to stale session",
        "--tool",
        "claude_code:test-sender",
        "--tmux-bin",
        &fake_tmux,
    ]);
    assert!(!inject.status.success());
    let stderr = String::from_utf8_lossy(&inject.stderr);
    assert!(
        stderr.contains("stale managed session"),
        "inject must fail loud for stale managed sessions; stderr={stderr}"
    );

    let reaped = workspace.json(&["sessions", "--reap", "--json", "--tmux-bin", &fake_tmux]);
    assert_eq!(
        reaped["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "--reap must tombstone stale sessions"
    );
    let reaped_again = workspace.json(&["sessions", "--reap", "--json", "--tmux-bin", &fake_tmux]);
    assert_eq!(
        reaped_again["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "--reap must be idempotent"
    );
}

#[test]
fn gone_managed_session_blocks_inject_instead_of_silent_ledger_fallback() {
    // Regression for the live-caught silent-degradation bug (2026-06-27): an
    // inject naming a managed session that is gone/renumbered/reaped must FAIL
    // LOUDLY, not silently degrade to a ledger-only write. The session name is a
    // syntactically valid agent-id, so without the `prior_managed_session` gate
    // it would resolve to `LedgerAgent` and the message would vanish into an
    // inbox the sender never intended.
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-gone-session-inject");
    let fake_tmux = workspace.cwd.join("fake-tmux-gone.sh");
    write_executable(
        &fake_tmux,
        r#"#!/bin/sh
case "$1" in
  new-session) exit 0 ;;
  list-panes) echo "no server running on /tmp/rally-test" >&2; exit 1 ;;
  kill-session) echo "can't find session: $3" >&2; exit 1 ;;
  *) exit 0 ;;
esac
"#,
    );
    let fake_tmux = fake_tmux.to_string_lossy().to_string();

    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "ghost",
        "--backend",
        "tmux",
        "--tmux-bin",
        &fake_tmux,
    ]);
    let name = run["data"]["run"]["session"]["name"]
        .as_str()
        .unwrap()
        .to_string();

    // Reap tombstones the stale session — it is now fully gone from active
    // session state (the historical `session` facts remain in the ledger).
    let reaped = workspace.json(&["sessions", "--reap", "--json", "--tmux-bin", &fake_tmux]);
    assert_eq!(
        reaped["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "--reap must tombstone the stale session before the inject"
    );

    let inject = workspace.output(&[
        "inject",
        &name,
        "--json",
        "--text",
        "must not vanish into a ledger inbox",
        "--tool",
        "claude_code:test-sender",
        "--tmux-bin",
        &fake_tmux,
    ]);
    assert!(
        !inject.status.success(),
        "inject to a gone managed session must fail; stdout={} stderr={}",
        String::from_utf8_lossy(&inject.stdout),
        String::from_utf8_lossy(&inject.stderr),
    );
    let stderr = String::from_utf8_lossy(&inject.stderr);
    assert!(
        stderr.contains("no longer active"),
        "inject must fail loud for a gone/renumbered managed session (not silent ledger fallback); stderr={stderr}"
    );
}

#[test]
fn rally_inject_require_ack_timeout_returns_ok_with_timeout_ack() {
    // Verifies that when --require-ack times out (no resolver writes a resolve
    // fact), the command exits 0 with ok:true and a structured timeout ack,
    // NOT an error envelope.  The message was durably recorded (content_fact
    // present) before the ack wait began — the caller must NOT re-inject.
    let workspace = Workspace::new("rally-inject-ack-timeout");
    let _daemon = maybe_start_daemon(&workspace.cwd, &workspace.home);

    workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "reviewer",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);

    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "codex",
        "--target",
        "claude_code:reviewer-01",
        "--subject",
        "handoff for ack-timeout test",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    // Inject with --require-ack but NO resolver thread — must time out.
    let (body, output) = workspace.json_with_status(&[
        "inject",
        "reviewer-01",
        "--json",
        "--handoff",
        handoff_id,
        "--require-ack",
        "--timeout-seconds",
        "1",
        "--tmux-bin",
        "/usr/bin/true",
    ]);

    // Must be ok:true (inject succeeded; only ack is pending).
    assert_eq!(output.status.code(), Some(0), "ack-timeout must exit 0");
    assert_eq!(body["ok"], true, "ack-timeout must return ok:true");
    assert_eq!(
        body["data"]["inject"]["ack_state"], "timeout",
        "ack_state must surface timeout"
    );
    assert_eq!(
        body["data"]["inject"]["verified_received"], false,
        "target receipt must be false until target-authored Rally evidence appears"
    );

    // delivery + content fact must be present (message was recorded before wait).
    assert_eq!(
        body["data"]["inject"]["delivered"], false,
        "empty capture cannot establish landing, regardless of ack timeout"
    );
    // --handoff inject: content_fact is None (handoff fact already in channel).
    // That's expected — just confirm the field exists (it's null/absent for --handoff).

    // ack must be the structured timeout object.
    let ack = &body["data"]["inject"]["ack"];
    assert_eq!(
        ack["resolved"], false,
        "ack.resolved must be false on timeout"
    );
    assert_eq!(
        ack["received"], false,
        "ack.received must be false on timeout"
    );
    assert_eq!(
        ack["assume_received"], false,
        "timeout means assume the target did not receive/read the injection"
    );
    assert_eq!(ack["timed_out"], true, "ack.timed_out must be true");
    assert!(
        ack["waited_seconds"].as_u64().unwrap_or(0) >= 1,
        "ack.waited_seconds must reflect the timeout duration"
    );
    assert!(!ack["after_seq"].is_null(), "ack.after_seq must be present");
    assert_eq!(
        body["data"]["inject"]["fallback_plan"]["assumption"], "not_received",
        "timeout must return a fallback plan that treats missing ACK as not received"
    );

    workspace.json(&[
        "say",
        "resolve",
        "--json",
        "--tool",
        "claude_code:reviewer-01",
        "--ref",
        handoff_id,
        "--subject",
        "late target ACK after sender timeout",
    ]);
    assert_eq!(
        canonical_fact_count(&workspace.cwd, "resolve", handoff_id),
        1,
        "a late target ACK must close canonically exactly once"
    );
}

#[test]
fn rally_run_assigns_numbered_agent_ids() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-run-numbered-ids");

    let first_claude = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert_eq!(first_claude["data"]["run"]["session"]["name"], "claude-01");
    assert_eq!(
        first_claude["data"]["run"]["session"]["session_id"],
        "claude-01"
    );
    assert_eq!(
        first_claude["data"]["run"]["session"]["tool"],
        "claude_code:01"
    );
    assert_eq!(
        first_claude["data"]["run"]["session"]["target"],
        "rally-claude-01"
    );

    let second_claude = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert_eq!(second_claude["data"]["run"]["session"]["name"], "claude-02");
    assert_eq!(
        second_claude["data"]["run"]["session"]["session_id"],
        "claude-02"
    );
    assert_eq!(
        second_claude["data"]["run"]["session"]["tool"],
        "claude_code:02"
    );

    let reviewer = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "reviewer",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert_eq!(reviewer["data"]["run"]["session"]["name"], "reviewer-01");
    assert_eq!(
        reviewer["data"]["run"]["session"]["session_id"],
        "claude-reviewer-01"
    );
    assert_eq!(
        reviewer["data"]["run"]["session"]["tool"],
        "claude_code:reviewer-01"
    );

    let second_reviewer = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "reviewer",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert_eq!(
        second_reviewer["data"]["run"]["session"]["name"],
        "reviewer-02"
    );
    assert_eq!(
        second_reviewer["data"]["run"]["session"]["tool"],
        "claude_code:reviewer-02"
    );

    let first_codex = workspace.json(&[
        "run",
        "codex",
        "--json",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert_eq!(first_codex["data"]["run"]["session"]["name"], "codex-01");
    assert_eq!(
        first_codex["data"]["run"]["session"]["session_id"],
        "codex-01"
    );
    assert_eq!(first_codex["data"]["run"]["session"]["tool"], "codex:01");

    // A second session with the same --tool but a different name is now
    // allowed (a lead may hold multiple managed sessions).  The rejection
    // guard fires only on a true duplicate: same session-id.
    // Force the collision by pinning --session-id to the already-live id.
    let duplicate_session_id = workspace.output(&[
        "run",
        "codex",
        "--json",
        "--backend",
        "tmux",
        "--session-id",
        "codex-01",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert!(!duplicate_session_id.status.success());
    let stderr = String::from_utf8_lossy(&duplicate_session_id.stderr);
    assert!(
        stderr.contains("already uses") && stderr.contains("codex-01"),
        "error must name the conflicting session-id; got: {stderr}"
    );
}

#[test]
fn rally_run_reserves_numbered_ids_under_parallel_launch() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-run-parallel-numbered-ids");
    // Daemon-serving mode (F4) when RALLY_TEST_RALLYD=1; no-op otherwise. Held
    // alive through the parallel launches AND the final `sessions` read below.
    let _daemon = maybe_start_daemon(&workspace.cwd, &workspace.home);
    // Scale concurrency to the host. The reservation is CAS-atomic (uniqueness
    // holds at any N — that is what this test asserts), so the only thing a
    // fixed high N buys is over-subscription on constrained CI runners (24
    // processes on 2 cores => spurious watchdog timeouts). Scale to the machine:
    // full stress locally, still-meaningful concurrency on a small runner.
    let n: usize = std::thread::available_parallelism()
        .map(|p| (p.get() * 4).clamp(8, 24))
        .unwrap_or(8);
    // DAEMON-SERVING ENVELOPE (L10): daemon mode now runs the SAME full stress N
    // as the no-daemon default. The former N≤12 cap existed only because the
    // daemon's accept loop drained one connection per ~100ms wake and bound its
    // listen backlog to the platform default, so a burst of >~14 concurrent
    // connects transiently overflowed the kernel queue and got refused
    // (ECONNREFUSED) — which the client's fresh-connect-per-op path misread as
    // R6's retryable "daemon stopped mid-request; retry". That robustness gap is
    // now fixed at three points that compose: (1) the accept loop drains ALL
    // pending connections per wake, (2) the listener uses an explicit large
    // backlog (LISTEN_BACKLOG=1024), and (3) the client retries a transient
    // connect refusal a few times with short jittered backoff before surfacing
    // the dead-socket error. The daemon stays a single total-order writer; only
    // ACCEPT concurrency widened. So this hammer once again runs at the full
    // clamp — a real falsification of #50 (0 corruption/drop/dup through the
    // single writer) at the run-id test's max N. Both direct and routed
    // launches below receive enough timeout headroom for this stress test.
    let handles = (0..n)
        .map(|_| {
            let cwd = workspace.cwd.clone();
            let home = workspace.home.clone();
            thread::spawn(move || {
                let mut cmd = Command::new(env!("CARGO_BIN_EXE_rally"));
                cmd.current_dir(cwd)
                    .env("HOME", home)
                    .env("RALLY_NO_WORKTREE", "1")
                    .args([
                        "run",
                        "claude",
                        "--json",
                        "--backend",
                        "tmux",
                        "--tmux-bin",
                        "/usr/bin/true",
                        "--timeout-ms",
                        "20000",
                    ]);
                // Both routed and direct writes can queue: direct commands
                // contend on direct.owner.lock. This test verifies unique ids,
                // not the default watchdog under host load.
                cmd.output().unwrap()
            })
        })
        .collect::<Vec<_>>();

    let mut returned_session_ids = BTreeSet::new();
    for handle in handles {
        let output = handle.join().unwrap();
        assert!(
            output.status.success(),
            "stderr: {}\nstdout: {}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        let response: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
            panic!(
                "successful rally run returned invalid JSON: {err}\nstderr: {}\nstdout: {}",
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&output.stdout)
            )
        });
        assert_eq!(
            response["command"], "run",
            "successful child must report a completed run, not a watchdog fallback: {response}"
        );
        let returned_session_id = response["data"]["run"]["session"]["session_id"]
            .as_str()
            .expect("run response must include session_id")
            .to_string();
        assert!(
            returned_session_ids.insert(returned_session_id.clone()),
            "two successful rally run children returned the same session_id {returned_session_id}"
        );
    }
    assert_eq!(returned_session_ids.len(), n);

    let sessions_resp = workspace.json(&["sessions", "--json"]);
    let sessions = sessions_resp["data"]["sessions"]["sessions"]
        .as_array()
        .unwrap();
    assert_eq!(sessions.len(), n);
    let names = sessions
        .iter()
        .map(|session| session["name"].as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    let tools = sessions
        .iter()
        .map(|session| session["tool"].as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    // The correctness property: N concurrent launches yield N DISTINCT ids.
    assert_eq!(names.len(), n);
    assert_eq!(tools.len(), n);
    assert!(names.contains("claude-01"));
    assert!(names.contains(&format!("claude-{n:02}")));
    assert!(tools.contains("claude_code:01"));
    assert!(tools.contains(&format!("claude_code:{n:02}")));
}

#[test]
fn rally_run_removes_session_reservation_when_backend_start_fails() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-run-failed-start");

    let output = workspace.output(&[
        "run",
        "claude",
        "--json",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/false",
    ]);
    assert!(!output.status.success());

    let sessions = workspace.json(&["sessions", "--json"]);
    assert_eq!(
        sessions["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn rally_next_and_inject_emit_wake_intent_facts() {
    let workspace = Workspace::new("rally-wake-intent");

    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "claude_code",
        "--target",
        "codex",
        "--subject",
        "wake codex for review",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    let next = workspace.json(&["next", "--json", "--tool", "codex"]);
    assert_matches_schema("agent-rally.command.next.v1.json", &next);
    assert_eq!(next["data"]["next"]["action"], "respond_to_handoff");
    assert_eq!(next["data"]["wake_intent"]["kind"], "wake");
    assert_eq!(next["data"]["wake_intent"]["target"], "codex");
    assert_eq!(next["data"]["wake_intent"]["ref"], handoff_id);
    assert_eq!(next["data"]["wake_intent"]["status"], "pending");
    let next_wake_id = next["data"]["wake_intent"]["event_id"].as_str().unwrap();
    let repeated_next = workspace.json(&["next", "--json", "--tool", "codex"]);
    assert_eq!(
        repeated_next["data"]["wake_intent"]["event_id"], next_wake_id,
        "an identical pending next wake must be reused"
    );
    let recent = workspace.json(&["recent", "--all", "--json", "--limit", "100"]);
    let matching_wakes = recent["data"]["recent"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| {
            row["fact"]["kind"] == "wake"
                && row["fact"]["target"] == "codex"
                && row["fact"]["ref"] == handoff_id
        })
        .count();
    assert_eq!(matching_wakes, 1, "repeated next must not grow wake facts");
    let located_next_wake = workspace.json(&["locate", next_wake_id, "--json"]);
    assert_eq!(
        located_next_wake["data"]["locate"]["located"]["source"],
        "room"
    );

    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "reviewer",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert_eq!(
        run["data"]["run"]["session"]["tool"],
        "claude_code:reviewer-01"
    );
    let inject = workspace.json(&[
        "inject",
        "reviewer-01",
        "--json",
        "--handoff",
        handoff_id,
        "--wait-ack",
        "--timeout-seconds",
        "1",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert_matches_schema("agent-rally.command.inject.v1.json", &inject);
    assert_eq!(inject["data"]["inject"]["wake_intent"]["kind"], "wake");
    assert_eq!(
        inject["data"]["inject"]["wake_intent"]["target"],
        "claude_code:reviewer-01"
    );
    assert_eq!(inject["data"]["inject"]["wake_intent"]["ref"], handoff_id);
    assert_eq!(inject["data"]["inject"]["wake_intent"]["status"], "failed");
    assert_eq!(
        inject["data"]["inject"]["require_ack"], true,
        "explicit wait requires a target ACK"
    );
    assert_eq!(
        inject["data"]["inject"]["ack_state"], "timeout",
        "without a target-authored Rally response, inject must time out"
    );
    assert_eq!(
        inject["data"]["inject"]["verified_received"], false,
        "no target ACK means assume the injected prompt was not received"
    );
    assert_eq!(
        inject["data"]["inject"]["ack"]["received"], false,
        "timeout ACK object must explicitly mark received=false"
    );
    assert_eq!(
        inject["data"]["inject"]["fallback_plan"]["fallbacks"]
            .as_array()
            .unwrap()
            .len(),
        4,
        "timeout must return concrete fallback choices"
    );
}

#[test]
fn rally_next_audit_is_observation_only() {
    let workspace = Workspace::new("rally-next-audit");
    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "claude_code",
        "--target",
        "codex",
        "--subject",
        "audit this handoff",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    let before = workspace.json(&["room", "--json"]);
    let before_seq = before["data"]["room"]["max_seq"].as_i64().unwrap();

    let next = workspace.json(&["next", "--audit", "--json", "--tool", "codex"]);
    assert_eq!(next["data"]["next"]["action"], "respond_to_handoff");
    assert_eq!(next["data"]["next"]["target_event_id"], handoff_id);
    assert!(next["data"]["wake_intent"].is_null());

    let after = workspace.json(&["room", "--json"]);
    assert_eq!(
        after["data"]["room"]["max_seq"].as_i64().unwrap(),
        before_seq,
        "--audit must not append presence, wake, or read facts"
    );
}

/// f5 (2026-07-09): the test above only asserted `--audit`'s output against
/// LITERAL expected values — it never proved audit picks the SAME thing a
/// real `next` call would have acted on. This seeds two workspaces with
/// IDENTICAL fixture state, runs plain `next` against one and
/// `next --audit` against the other, and asserts the two agree pairwise on
/// `action` + `target_event_id` (not just that each individually looks
/// plausible). Two workspaces (rather than sequential calls on one) keep
/// "identical state" honest — a prior non-audit `next` call would itself
/// mutate the room (read-checkpoint / wake-intent facts) before the audit
/// call ran, which is exactly the side effect audit exists to avoid.
#[test]
fn rally_next_audit_matches_default_next_action() {
    fn seed(name: &str) -> (Workspace, String) {
        let workspace = Workspace::new(name);
        let handoff = workspace.json(&[
            "say",
            "handoff",
            "--json",
            "--tool",
            "claude_code",
            "--target",
            "codex",
            "--subject",
            "audit-vs-default parity handoff",
        ]);
        let handoff_id = handoff["data"]["say"]["fact"]["event_id"]
            .as_str()
            .unwrap()
            .to_string();
        (workspace, handoff_id)
    }

    // `event_id`s carry a per-process nonce/timestamp component, so they
    // are never literally identical across two independently-seeded
    // workspaces — the point of comparison is STRUCTURAL identity of state
    // (one handoff addressed to "codex", nothing else), verified below by
    // asserting each workspace's `next` call resolves to ITS OWN seeded
    // handoff, then comparing `action` pairwise.
    let (default_ws, default_handoff_id) = seed("rally-next-audit-parity-default");
    let (audit_ws, audit_handoff_id) = seed("rally-next-audit-parity-audit");

    let default_next = default_ws.json(&["next", "--json", "--tool", "codex"]);
    let audit_next = audit_ws.json(&["next", "--audit", "--json", "--tool", "codex"]);

    assert_eq!(
        default_next["data"]["next"]["action"], audit_next["data"]["next"]["action"],
        "default `next` and `next --audit` must agree on `action` for identical state"
    );
    // Sanity: each call resolved to ITS OWN seeded handoff (proves the
    // action agreement above isn't coincidental — both independently
    // targeted the fact the fixture actually created).
    assert_eq!(
        default_next["data"]["next"]["target_event_id"], default_handoff_id,
        "default `next` must resolve to the seeded handoff"
    );
    assert_eq!(
        audit_next["data"]["next"]["target_event_id"], audit_handoff_id,
        "`next --audit` must resolve to the seeded handoff"
    );
}

/// B17: verify that `locate` and `recent` use only the rooms registry (per-repo
/// `.rally/log`) — legacy-only facts in `apps/<slug>/changes.jsonl` are NOT
/// returned because the `--include-legacy` flag has been retired. Cross-repo
/// rooms-based discovery still works normally via the global index.
#[test]
fn rally_locate_and_recent_discover_rooms_without_legacy() {
    let (home, _home_guard) = temp_path("rally-discovery-home");
    // B17: global index is opt-in; these workspaces use cross-repo locate/recent.
    let repo_a = Workspace::new_with_home("rally-discovery-a", &home).with_global_index();
    let repo_b = Workspace::new_with_home("rally-discovery-b", &home).with_global_index();

    let decision = repo_a.json(&[
        "say",
        "decision",
        "--json",
        "--tool",
        "codex",
        "--subject",
        "repo a decision",
    ]);
    let decision_id = decision["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap();
    let artifact = repo_b.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "claude_code",
        "--subject",
        "repo b artifact",
        "--uri",
        "file:artifact.md",
    ]);
    let artifact_id = artifact["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap();

    // Cross-repo locate: repo_b can locate a fact written by repo_a via the
    // global rooms index.
    let located = repo_b.json(&["locate", decision_id, "--json"]);
    assert_matches_schema("agent-rally.command.locate.v1.json", &located);
    assert_eq!(located["data"]["locate"]["located"]["source"], "room");
    assert_eq!(
        located["data"]["locate"]["located"]["fact"]["event_id"].as_str(),
        Some(decision_id)
    );
    assert!(
        located["data"]["locate"]["located"]["repo_root"]
            .as_str()
            .unwrap()
            .contains("rally-discovery-a-cwd")
    );

    // Seed a legacy-only fact under apps/ — it must NOT surface in locate or recent.
    let legacy_dir = home.join(".agent-rally-point/apps/repo_legacy");
    fs::create_dir_all(&legacy_dir).unwrap();
    fs::write(
        legacy_dir.join("changes.jsonl"),
        r#"{"local_seq":7,"event":{"id":"evt_legacy_wake","kind":"handoff","subject":"legacy wake","time":"2026-05-28T00:00:00Z"}}"#,
    )
    .unwrap();

    // locate does NOT find the legacy-only event (no --include-legacy flag exists).
    let not_found = repo_b.json(&["locate", "evt_legacy_wake", "--json"]);
    assert!(
        not_found["data"]["locate"]["located"].is_null(),
        "legacy-only event must NOT be found by locate after flag retirement; got: {:?}",
        not_found["data"]["locate"]["located"]
    );

    // recent --all returns room-based rows (including artifact from repo_b);
    // the legacy-only record is not present.
    let recent = repo_b.json(&["recent", "--all", "--json", "--limit", "10"]);
    assert_matches_schema("agent-rally.command.recent.v1.json", &recent);
    assert!(
        recent["data"]["recent"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["fact"]["event_id"].as_str() == Some(artifact_id)),
        "recent must include the room-based artifact fact"
    );
    assert!(
        !recent["data"]["recent"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["record"]["event"]["id"] == "evt_legacy_wake"),
        "recent must NOT include the legacy-only event after flag retirement"
    );
}

#[test]
fn rally_refresh_does_not_clobber_corrupt_room_index() {
    let (home, _home_guard) = temp_path("rally-corrupt-index-home");
    // B17: global index is opt-in; this test exercises the corrupt-index recovery path.
    let workspace = Workspace::new_with_home("rally-corrupt-index", &home).with_global_index();
    let index_path = home.join(".agent-rally-point/rooms/v1/index.json");
    fs::create_dir_all(index_path.parent().unwrap()).unwrap();
    fs::write(&index_path, "{not-json").unwrap();

    let artifact = workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "codex",
        "--subject",
        "keeps corrupt index",
    ]);
    let artifact_id = artifact["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap();

    assert_eq!(fs::read_to_string(&index_path).unwrap(), "{not-json");

    let recent = workspace.json(&["recent", "--all", "--json", "--limit", "10"]);
    assert!(
        recent["data"]["recent"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning["code"] == "room_index_unreadable")
    );
    assert!(
        recent["data"]["recent"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["fact"]["event_id"].as_str() == Some(artifact_id))
    );
}

#[test]
fn rally_no_global_index_env_var_skips_home_index() {
    // R3: per-repo segmentation — `RALLY_NO_GLOBAL_INDEX=1` opts every rally
    // invocation out of writing to or reading from the home-dir index file.
    // Per-repo facts (in <repo_root>/.rally/) keep working normally; only the
    // cross-repo "what other rooms exist?" surface goes silent.
    let (home, _home_guard) = temp_path("rally-no-global-index-home");
    let workspace = Workspace::new_with_home("rally-no-global-index", &home);
    let index_path = home.join(".agent-rally-point/rooms/v1/index.json");

    // Sanity: at the moment, this directory shouldn't exist yet.
    assert!(!index_path.exists());

    let output = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_NO_GLOBAL_INDEX", "1")
        .args([
            "say",
            "artifact",
            "--json",
            "--tool",
            "codex",
            "--subject",
            "no-global-index write",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // The home-dir index file must not have been created.
    assert!(
        !index_path.exists(),
        "RALLY_NO_GLOBAL_INDEX=1 must skip writes to {}",
        index_path.display()
    );

    // The per-repo segment log + db, however, *must* exist — coordination
    // within this repo is unaffected. R5 superseded the R1 monolith
    // (`.rally/ledger.jsonl`) with per-engagement segments under
    // `.rally/log/<engagement>.jsonl`; at least one segment must be present
    // after a successful `rally enter` / `rally say` round-trip.
    let log_dir = workspace.cwd.join(".rally/log");
    assert!(
        log_dir.exists() && log_dir.is_dir(),
        "expected .rally/log/ to exist"
    );
    let segment_count = std::fs::read_dir(&log_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x == "jsonl")
        })
        .count();
    assert!(
        segment_count >= 1,
        "expected at least one .rally/log/*.jsonl segment, got {segment_count}"
    );
    assert!(workspace.cwd.join(".rally/facts.db").exists());

    // `recent --all` still works; it just collapses to "this repo only" and
    // emits no `room_index_unreadable` warning.
    let recent_output = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_NO_GLOBAL_INDEX", "1")
        .args(["recent", "--all", "--json", "--limit", "10"])
        .output()
        .unwrap();
    assert!(recent_output.status.success());
    let recent: Value = serde_json::from_slice(&recent_output.stdout).unwrap();
    assert!(
        recent["data"]["recent"]["warnings"]
            .as_array()
            .map(|w| w
                .iter()
                .all(|warning| warning["code"] != "room_index_unreadable"))
            .unwrap_or(true),
        "no room_index_unreadable warning expected in fully-isolated mode"
    );
}

#[test]
fn linked_git_worktree_uses_common_room() {
    let (home, _home_guard) = temp_path("rally-common-room-home");
    let primary = Workspace::new_with_home("rally-common-room-main", &home);
    let (cwd, cwd_guard) = temp_path("rally-common-room-linked");
    let linked = Workspace {
        cwd,
        home: home.clone(),
        global_index: false,
        suppress_worktree: true,
        _roots: vec![cwd_guard],
    };
    fs::create_dir_all(&linked.cwd).unwrap();
    let linked_git_dir = primary.cwd.join(".git/worktrees/rally-common-room-linked");
    fs::create_dir_all(&linked_git_dir).unwrap();
    fs::write(linked_git_dir.join("commondir"), "../..\n").unwrap();
    fs::write(
        linked.cwd.join(".git"),
        format!("gitdir: {}\n", linked_git_dir.display()),
    )
    .unwrap();

    linked.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "codex",
        "--subject",
        "shared room from linked worktree",
        "--path",
        "src/lib.rs",
    ]);

    assert!(primary.cwd.join(".rally/facts.db").exists());
    assert!(!linked.cwd.join(".rally/facts.db").exists());
    let room = primary.json(&["room", "--json"]);
    // Component B: say claim auto-registers presence(1)+lead(2)+claim(3).
    assert_eq!(room["data"]["room"]["max_seq"], 3);
}

/// GAP AGEN-RUN-m718t1ht7kgbrgpghfz41: `rally run --shared` from inside a
/// linked worktree started the agent in the MAIN checkout, because the session
/// cwd was the common repo root that also locates the room. The session must
/// start in the caller's own worktree while the room stays shared.
#[test]
fn shared_run_from_linked_worktree_starts_in_callers_worktree() {
    let (home, _home_guard) = temp_path("rally-shared-cwd-home");
    let primary = Workspace::new_with_home("rally-shared-cwd-main", &home);
    let (cwd, cwd_guard) = temp_path("rally-shared-cwd-linked");
    let linked = Workspace {
        cwd,
        home: home.clone(),
        global_index: false,
        suppress_worktree: false,
        _roots: vec![cwd_guard],
    };
    fs::create_dir_all(linked.cwd.join("nested")).unwrap();
    let linked_git_dir = primary.cwd.join(".git/worktrees/rally-shared-cwd-linked");
    fs::create_dir_all(&linked_git_dir).unwrap();
    fs::write(linked_git_dir.join("commondir"), "../..\n").unwrap();
    fs::write(
        linked.cwd.join(".git"),
        format!("gitdir: {}\n", linked_git_dir.display()),
    )
    .unwrap();
    let linked_root = linked.cwd.canonicalize().unwrap();
    let primary_root = primary.cwd.canonicalize().unwrap();
    // Start from a subdirectory: the session cwd is the worktree top level.
    let caller = Workspace {
        cwd: linked.cwd.join("nested"),
        home: home.clone(),
        global_index: false,
        suppress_worktree: false,
        _roots: Vec::new(),
    };

    let run = caller.json(&[
        "run",
        "codex",
        "--name",
        "probe",
        "--shared",
        "--task",
        "hello",
        "--dry-run",
        "--json",
    ]);
    let session = &run["data"]["run"]["session"];
    assert_eq!(
        session["cwd"].as_str().map(PathBuf::from),
        Some(linked_root.clone()),
        "shared session must start in the caller's worktree, not {}; session={session}",
        primary_root.display()
    );
    let start = run["data"]["run"]["commands"]["start"].to_string();
    assert!(
        start.contains(&format!("cd {}", linked_root.display())),
        "start command must cd into the caller's worktree; start={start}"
    );
    assert!(
        !start.contains(&format!("cd {} ", primary_root.display())),
        "start command must not cd into the main checkout; start={start}"
    );

    let text = caller.output(&[
        "run",
        "codex",
        "--name",
        "probe",
        "--shared",
        "--task",
        "hello",
        "--dry-run",
    ]);
    assert!(text.status.success());
    assert!(
        String::from_utf8_lossy(&text.stdout).contains(&format!("cwd={}", linked_root.display())),
        "human output must name the chosen directory; stdout={}",
        String::from_utf8_lossy(&text.stdout)
    );
}

// Plan F functional core (Chunk 3): the herdr backend is removed; the
// `rally_uses_native_herdr_and_cmux_managed_session_commands` test split
// into two: (1) `rally_run_rejects_herdr_backend_with_clear_error` and
// (2) `rally_uses_native_cmux_managed_session_commands` (the cmux half
// is preserved verbatim — tmux + cmux are the only remaining backends).
#[test]
fn rally_run_rejects_herdr_backend_with_clear_error() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-herdr-removed");

    // `rally run --backend herdr` must fail with a clear usage error. Since
    // 95dbb43 the retired backend gets the generic "unsupported backend"
    // diagnostic rather than a Plan F-specific message. The 34-caller audit
    // (tools/check_inject_callsites.sh) is unaffected because no rally
    // CALLER passes `--backend herdr` on the inject critical path
    // (audit-verified pre-removal).
    let output = workspace.output(&[
        "run",
        "claude",
        "--json",
        "--name",
        "herdr-removed",
        "--backend",
        "herdr",
    ]);
    assert!(
        !output.status.success(),
        "--backend herdr must fail; got success"
    );
    // The error envelope is JSON-on-stderr per rally's error contract.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unsupported backend herdr"),
        "error must name herdr as an unsupported backend; got: {stderr}"
    );
}

#[test]
fn rally_uses_native_cmux_managed_session_commands() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-native-session-backends");

    let cmux_bin = workspace.cwd.join("fake-cmux");
    fs::write(
        &cmux_bin,
        "#!/bin/sh\ncase \"$1\" in\n new-workspace) echo workspace:cmux-builder ;;\n close-workspace) touch \"$0.stopped\" ;;\n list-workspaces) if [ -f \"$0.stopped\" ]; then echo 'no server running' >&2; exit 1; fi ;;\nesac\n",
    )
    .unwrap();
    let mut permissions = fs::metadata(&cmux_bin).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&cmux_bin, permissions).unwrap();
    let cmux_bin = cmux_bin.to_str().unwrap();

    let cmux = workspace.json(&[
        "run",
        "codex",
        "--json",
        "--name",
        "cmux-builder",
        "--backend",
        "cmux",
        "--cmux-bin",
        cmux_bin,
    ]);
    assert_eq!(cmux["schema"], "agent-rally.command.run.v1");
    assert_matches_schema("agent-rally.command.run.v1.json", &cmux);
    assert_eq!(cmux["data"]["run"]["session"]["backend"], "cmux");
    assert_eq!(
        cmux["data"]["run"]["session"]["target"],
        "workspace:cmux-builder"
    );
    assert_eq!(
        cmux["data"]["run"]["commands"]["start"][0][1],
        "new-workspace"
    );
    assert!(
        !cmux["data"]["run"]["commands"]["start"][0]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg == "--command")
    );
    assert!(
        cmux["data"]["run"]["commands"]["start"][0]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg == "--layout")
    );
    let cmux_layout = cmux["data"]["run"]["commands"]["start"][0]
        .as_array()
        .unwrap()
        .windows(2)
        .find(|pair| pair[0] == "--layout")
        .and_then(|pair| pair[1].as_str())
        .unwrap();
    let cmux_layout: serde_json::Value = serde_json::from_str(cmux_layout).unwrap();
    assert_eq!(cmux_layout["pane"]["surfaces"][0]["type"], "terminal");
    let cmux_command = cmux_layout["pane"]["surfaces"][0]["command"]
        .as_str()
        .unwrap();
    assert!(
        cmux_command.contains("RALLY_SESSION_ID=codex-cmux-builder-01"),
        "{cmux_command}"
    );
    assert!(
        cmux_command.contains("RALLY_TOOL_ID=codex:cmux-builder-01"),
        "{cmux_command}"
    );
    assert!(cmux_command.contains(" codex -c "), "{cmux_command}");
    assert!(
        cmux_command
            .contains("'shell_environment_policy.set.RALLY_TOOL_ID=\"codex:cmux-builder-01\"'"),
        "{cmux_command}"
    );

    let cmux_inject = workspace.json(&[
        "inject",
        "cmux-builder-01",
        "--json",
        "--text",
        "hello cmux",
        "--cmux-bin",
        cmux_bin,
    ]);
    assert_eq!(cmux_inject["data"]["inject"]["commands"][0][1], "send-key");
    assert_eq!(cmux_inject["data"]["inject"]["commands"][0][4], "ctrl+u");
    assert_eq!(cmux_inject["data"]["inject"]["commands"][1][1], "send");
    // RC-041 gap 3A (2026-08-04): the delivered payload now carries a
    // provenance label, so this expectation changed from the bare message to
    // the labelled form. Injected text lands in the recipient as a USER TURN,
    // indistinguishable from its operator's own typing, and rally authenticates
    // no sender — the label is the only thing that tells the recipient which it
    // is reading. It is unconditional BY DESIGN: `--tool` is self-asserted, so
    // any carve-out (self-inject, unnamed caller) would be one a peer could
    // select its way into. `--tool` is omitted here, so the label says
    // `(none stated)` — a form no valid agent id can render as — rather than
    // naming the CLI's `unknown` placeholder as if it were an agent.
    // The label is asserted here, on the `commands` the envelope reports,
    // because that array IS the delivered bytes; the security contract itself
    // is graded in tests/inject_security.rs.
    let cmux_body = cmux_inject["data"]["inject"]["commands"][1][4]
        .as_str()
        .expect("cmux inject body");
    assert!(cmux_body.starts_with(
        "[RALLY MESSAGE FRAME | sender=(none stated) (claimed, unverified) | intent=directive | control-attempt=yes"
    ));
    assert!(cmux_body.ends_with("] hello cmux"));
    assert_eq!(cmux_inject["data"]["inject"]["commands"][2][1], "send-key");
    assert_eq!(cmux_inject["data"]["inject"]["commands"][2][4], "enter");

    let cmux_stop = workspace.json(&["stop", "cmux-builder-01", "--json", "--cmux-bin", cmux_bin]);
    assert_eq!(
        cmux_stop["data"]["stop"]["commands"][0][1],
        "close-workspace"
    );

    // Plan F functional core (Chunk 3): herdr_stop assertion removed
    // (Backend::Herdr is gone; the corresponding rally_run_rejects_*
    // test above covers the negative path).
}

#[test]
fn rally_room_is_queryable_by_tool_role_path_event_thread_and_since() {
    let workspace = Workspace::new("rally-query");
    let claim = workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "codex",
        "--role",
        "builder",
        "--thread-id",
        "thread-query",
        "--path",
        "src/main.rs",
        "--subject",
        "codex owns main",
    ]);
    let claim_id = claim["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    workspace.json(&[
        "say",
        "decision",
        "--json",
        "--tool",
        "pi",
        "--role",
        "reviewer",
        "--thread-id",
        "thread-other",
        "--path",
        "docs/spec.md",
        "--subject",
        "docs decision",
    ]);

    let by_tool = workspace.json(&["room", "--json", "--tool", "codex"]);
    assert_eq!(by_tool["data"]["query"]["tool"], "codex");
    assert_eq!(
        by_tool["data"]["room"]["active_claims"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // Component B: codex's first say auto-wrote a role:lead decision (tool=codex),
    // so querying by tool=codex returns 1 decision.
    assert_eq!(
        by_tool["data"]["room"]["current_decisions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let by_role_path = workspace.json(&[
        "room",
        "--json",
        "--role",
        "builder",
        "--path",
        "src/main.rs",
    ]);
    assert_eq!(
        by_role_path["data"]["room"]["active_claims"][0]["event_id"],
        claim_id
    );

    let by_event = workspace.json(&["room", "--json", "--event", claim_id]);
    assert_eq!(
        by_event["data"]["room"]["active_claims"][0]["event_id"],
        claim_id
    );

    let by_thread = workspace.json(&["room", "--json", "--thread", "thread-query"]);
    assert_eq!(
        by_thread["data"]["room"]["active_claims"][0]["thread_id"],
        "thread-query"
    );

    // Component B: say claim (codex) wrote presence(1)+lead(2)+claim(3).
    // say decision (pi) wrote presence(4)+decision(5). Use --since 3 so
    // the claim (seq=3) is excluded; the pi decision (seq=5) is included.
    let since = workspace.json(&["room", "--json", "--since", "3"]);
    assert_eq!(
        since["data"]["room"]["active_claims"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        since["data"]["room"]["current_decisions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn rally_json_errors_use_agent_cli_exit_codes() {
    let workspace = Workspace::new("rally-json-errors");
    let unknown = workspace.output(&["nope", "--json"]);
    assert_eq!(unknown.status.code(), Some(2));
    let body: Value = serde_json::from_slice(&unknown.stderr).unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["product"], "rally");
    assert_eq!(body["exit_code"], 2);

    let invalid = workspace.output(&["room", "--json", "--since", "later"]);
    assert_eq!(invalid.status.code(), Some(2));
    let body: Value = serde_json::from_slice(&invalid.stderr).unwrap();
    assert_eq!(body["exit_code"], 2);
    assert!(body["error"].as_str().unwrap().contains("invalid --since"));
}

#[test]
fn rally_say_persists_summary_round_trip() {
    let workspace = Workspace::new("rally-summary-roundtrip");

    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "codex",
        "--target",
        "claude_code",
        "--subject",
        "needs review",
        "--summary",
        "Reviewer has enough context to proceed.",
    ]);
    assert_eq!(
        handoff["data"]["say"]["fact"]["summary"], "Reviewer has enough context to proceed.",
        "space-separated --summary must round-trip into fact.summary"
    );
    assert_eq!(handoff["data"]["say"]["fact"]["subject"], "needs review");

    let decision = workspace.json(&[
        "say",
        "decision",
        "--json",
        "--tool",
        "codex",
        "--subject",
        "binding call",
        "--summary=Adopt the finite pickup protocol.",
    ]);
    assert_eq!(
        decision["data"]["say"]["fact"]["summary"], "Adopt the finite pickup protocol.",
        "--summary=value form must round-trip into fact.summary"
    );
}

#[test]
fn rally_rejects_unknown_flags() {
    let workspace = Workspace::new("rally-argbag-flags");

    let output = workspace.output(&[
        "say",
        "--future-flag",
        "claim",
        "--json",
        "--tool=codex",
        "--subject",
        "unknown flags stay flags",
    ]);
    assert_eq!(output.status.code(), Some(2));
    let body: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("`--future-flag` is not expected")
    );
}

#[test]
fn rally_check_covers_completion_boundaries() {
    let workspace = Workspace::new("rally-check-phases");
    let session = "rally-check-phases-session";
    workspace.json_with_session(
        session,
        &[
            "say",
            "claim",
            "--json",
            "--tool",
            "codex",
            "--path",
            "src/lib.rs",
            "--subject",
            "finish lib",
        ],
    );

    let (before_complete, before_complete_output) = workspace.json_with_status_and_session(
        session,
        &[
            "check",
            "before-complete",
            "--json",
            "--tool",
            "codex",
            "--strict",
        ],
    );
    assert_eq!(before_complete_output.status.code(), Some(4));
    assert_eq!(before_complete["data"]["check"]["allow"], false);
    assert!(
        before_complete["data"]["check"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["code"] == "owned-active-claim")
    );

    let removed_phase = workspace.output(&["check", "after-artifact", "--json", "--tool", "codex"]);
    assert_eq!(removed_phase.status.code(), Some(2));
    let body: Value = serde_json::from_slice(&removed_phase.stderr).unwrap();
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("unsupported check phase after-artifact")
    );
}

#[test]
fn rally_supports_all_required_fact_kinds() {
    let workspace = Workspace::new("rally-facts");
    let session_id = "rally-facts-session";

    // R9-readback: release requires --ref <live-claim> and resolve requires
    // --ref <live-target>.  Write prerequisite facts first, then use their
    // event_ids for the state-transition facts.

    // Write a claim to release (also triggers presence+lead on first say).
    let pre_claim = workspace.json_with_session(
        session_id,
        &[
            "say",
            "claim",
            "--json",
            "--tool",
            "codex",
            "--subject",
            "pre-claim for release test",
            "--path",
            "src/lib.rs",
        ],
    );
    let pre_claim_id = pre_claim["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap();

    // Write a blocker to resolve.
    let pre_blocker = workspace.json_with_session(
        session_id,
        &[
            "say",
            "blocker",
            "--json",
            "--tool",
            "codex",
            "--subject",
            "pre-blocker for resolve test",
            "--path",
            "src/lib.rs",
        ],
    );
    let pre_blocker_id = pre_blocker["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap();

    // Kinds that don't need a ref.
    let simple_kinds = ["decision", "artifact", "handoff", "risk", "lesson"];
    for kind in simple_kinds {
        let fact = workspace.json_with_session(
            session_id,
            &[
                "say",
                kind,
                "--json",
                "--tool",
                "codex",
                "--subject",
                kind,
                "--path",
                "src/lib.rs",
                "--evidence",
                "observed",
            ],
        );
        assert_eq!(
            fact["data"]["say"]["fact"]["kind"], kind,
            "kind mismatch for {kind}"
        );
        assert_eq!(fact["data"]["say"]["fact"]["schema"], "agent-rally.fact.v1");
        rally_time::parse(fact["data"]["say"]["fact"]["created_at"].as_str().unwrap()).unwrap();
        assert_matches_schema("agent-rally.fact.v1.json", &fact["data"]["say"]["fact"]);
    }

    // R9: release --ref <live-claim>.
    let release_fact = workspace.json_with_session(
        session_id,
        &[
            "say",
            "release",
            "--json",
            "--tool",
            "codex",
            "--subject",
            "release",
            "--path",
            "src/lib.rs",
            "--ref",
            pre_claim_id,
        ],
    );
    assert_eq!(release_fact["data"]["say"]["fact"]["kind"], "release");
    assert_eq!(
        release_fact["data"]["say"]["fact"]["schema"],
        "agent-rally.fact.v1"
    );
    assert_matches_schema(
        "agent-rally.fact.v1.json",
        &release_fact["data"]["say"]["fact"],
    );
    // R9-readback: verified {room, seq} must be present in the response.
    assert!(
        release_fact["data"]["verified"]["seq"]
            .as_i64()
            .unwrap_or(0)
            > 0,
        "release must return verified.seq > 0"
    );
    assert!(
        !release_fact["data"]["verified"]["room"]
            .as_str()
            .unwrap_or("")
            .is_empty(),
        "release must return verified.room"
    );

    // R9: resolve --ref <live-blocker>.
    let resolve_fact = workspace.json_with_session(
        session_id,
        &[
            "say",
            "resolve",
            "--json",
            "--tool",
            "codex",
            "--subject",
            "resolve",
            "--path",
            "src/lib.rs",
            "--ref",
            pre_blocker_id,
        ],
    );
    assert_eq!(resolve_fact["data"]["say"]["fact"]["kind"], "resolve");
    assert_eq!(
        resolve_fact["data"]["say"]["fact"]["schema"],
        "agent-rally.fact.v1"
    );
    assert_matches_schema(
        "agent-rally.fact.v1.json",
        &resolve_fact["data"]["say"]["fact"],
    );
}

/// Component A: presence substrate (B16 acceptance test).
///
/// Verifies:
/// - `enter` as tool X → squads[] contains X, lead == X, room_id non-null.
/// - Second `enter` as tool Y → Y added to squads, lead still X.
/// - Presence fact survives a ledger replay (segment round-trip).
#[test]
fn presence_substrate_enter_writes_presence_and_lead() {
    let workspace = Workspace::new("rally-presence");

    // --- First enter: tool "alpha" ---
    let enter_a = workspace.json(&["enter", "--json", "--tool", "alpha"]);
    assert_eq!(enter_a["schema"], "agent-rally.command.enter.v1");
    let lead_context_a = &enter_a["data"]["lead_context"];
    assert_eq!(lead_context_a["current_lead"], "alpha");
    let lead_epoch = lead_context_a["lead_epoch"]
        .as_i64()
        .expect("enter should expose lead_epoch");
    assert!(lead_epoch > 0, "lead_epoch should be a ledger seq");
    assert_eq!(lead_context_a["self_role"], "lead");
    assert_eq!(lead_context_a["self_is_lead"], true);
    assert_eq!(lead_context_a["self_acknowledged"], false);
    assert_eq!(lead_context_a["current_lead_acknowledged"], false);
    // room_id must be a non-null, non-empty string (Component A requirement).
    let room_id = enter_a["data"]["enter"]["room_id"].as_str().unwrap();
    assert!(!room_id.is_empty(), "room_id must be non-empty");

    // Room projection after first enter must have alpha in squads and as lead.
    let room_a = workspace.json(&["room", "--json"]);
    let squads_a = room_a["data"]["room"]["squads"].as_array().unwrap();
    assert!(
        squads_a.iter().any(|s| s["tool"] == "alpha"),
        "squads must contain alpha after enter"
    );
    let alpha_injectability = room_a["data"]["agent_injectability"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["tool"] == "alpha")
        .expect("alpha injectability row");
    assert_eq!(alpha_injectability["injectable"], false);
    assert_eq!(
        alpha_injectability["status"], "presence_only_unmanaged",
        "enter-only agents must not look live-injectable"
    );
    assert_eq!(
        room_a["data"]["room"]["lead"], "alpha",
        "first entrant is lead"
    );

    // --- Second enter: tool "beta" ---
    let enter_b = workspace.json(&["enter", "--json", "--tool", "beta"]);
    let lead_context_b = &enter_b["data"]["lead_context"];
    assert_eq!(lead_context_b["current_lead"], "alpha");
    assert_eq!(lead_context_b["lead_epoch"], lead_epoch);
    assert_eq!(lead_context_b["self_role"], "participant");
    assert_eq!(lead_context_b["self_is_lead"], false);
    assert_eq!(lead_context_b["self_acknowledged"], false);
    assert_eq!(lead_context_b["current_lead_acknowledged"], false);
    let room_id_b = enter_b["data"]["enter"]["room_id"].as_str().unwrap();
    assert_eq!(room_id, room_id_b, "room_id stable across enters");

    let room_b = workspace.json(&["room", "--json"]);
    let squads_b = room_b["data"]["room"]["squads"].as_array().unwrap();
    assert!(
        squads_b.iter().any(|s| s["tool"] == "alpha"),
        "alpha still in squads after beta enters"
    );
    assert!(
        squads_b.iter().any(|s| s["tool"] == "beta"),
        "beta in squads after entering"
    );
    // Lead must still be alpha (first entrant).
    assert_eq!(
        room_b["data"]["room"]["lead"], "alpha",
        "lead stays with first entrant"
    );

    // --- B16 round-trip: delete facts.db, reopen from segments, re-check ---
    // Presence and lead facts must survive a full ledger replay.
    let facts_db = workspace.cwd.join(".rally/facts.db");
    std::fs::remove_file(&facts_db).ok();
    let _ = std::fs::remove_file(facts_db.with_extension("db-shm"));
    let _ = std::fs::remove_file(facts_db.with_extension("db-wal"));

    let room_replay = workspace.json(&["room", "--json"]);
    let squads_replay = room_replay["data"]["room"]["squads"].as_array().unwrap();
    assert!(
        squads_replay.iter().any(|s| s["tool"] == "alpha"),
        "alpha survives ledger replay"
    );
    assert!(
        squads_replay.iter().any(|s| s["tool"] == "beta"),
        "beta survives ledger replay"
    );
    assert_eq!(
        room_replay["data"]["room"]["lead"], "alpha",
        "lead survives ledger replay"
    );

    // Presence facts are readable via `recent` (the main non-room read path).
    let recent = workspace.json(&["recent", "--json"]);
    let rows = recent["data"]["recent"]["rows"].as_array().unwrap();
    assert!(
        rows.iter().any(|r| r["fact"]["kind"] == "presence"),
        "presence facts appear in recent rows"
    );
}

#[test]
fn next_exposes_tool_scoped_lead_context() {
    let workspace = Workspace::new("rally-next-lead-context");

    let enter_a = workspace.json(&["enter", "--json", "--tool", "alpha"]);
    let lead_epoch = enter_a["data"]["lead_context"]["lead_epoch"]
        .as_i64()
        .expect("enter should expose lead_epoch");
    let ack = workspace.json(&["ack", "--json", "--tool", "alpha"]);
    assert_eq!(ack["data"]["ack"]["acknowledged"], true);

    let next_b = workspace.json(&["next", "--json", "--tool", "beta"]);
    let lead_context = &next_b["data"]["lead_context"];
    assert_eq!(lead_context["current_lead"], "alpha");
    assert_eq!(lead_context["lead_epoch"], lead_epoch);
    assert_eq!(lead_context["self_role"], "participant");
    assert_eq!(lead_context["self_is_lead"], false);
    assert_eq!(lead_context["self_acknowledged"], false);
    assert_eq!(lead_context["current_lead_acknowledged"], true);
}

/// B17 — migrate-legacy: one-shot replay of legacy changes.jsonl into per-repo
/// ledger; idempotent on second run; legacy file untouched.
#[test]
fn rally_migrate_legacy_replays_and_is_idempotent() {
    let (home, _home_guard) = temp_path("rally-migrate-legacy-home");
    let workspace = Workspace::new_with_home("rally-migrate-legacy", &home);

    // Seed a legacy channel whose slug matches the workspace repo basename.
    let repo_basename = workspace
        .cwd
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("rally-migrate-legacy")
        .to_string();

    // Construct a minimal current-format rally fact line.
    let fact_json = serde_json::json!({
        "schema": "agent-rally.fact.v1",
        "event_id": "evt_migrate_test_001",
        "seq": 1,
        "thread_id": "thr_migrate_test",
        "kind": "decision",
        "tool": "codex",
        "role": null,
        "subject": "legacy migrate decision",
        "scope": [],
        "created_at": "2026-05-28T12:00:00Z",
        "summary": "seeded for B17 migrate test",
        "evidence": [],
        "target": null,
        "ref_id": null,
        "status": null,
        "severity": null,
        "uri": null,
        "session": null,
    })
    .to_string();

    // Seed legacy channel under the matching slug directory.
    let apps_dir = home.join(".agent-rally-point/apps").join(&repo_basename);
    fs::create_dir_all(&apps_dir).unwrap();
    let legacy_file = apps_dir.join("changes.jsonl");
    fs::write(&legacy_file, format!("{fact_json}\n")).unwrap();

    // Also seed a non-matching slug to confirm it is not migrated.
    let unrelated_dir = home.join(".agent-rally-point/apps/_unscoped");
    fs::create_dir_all(&unrelated_dir).unwrap();
    let unrelated_fact = serde_json::json!({
        "schema": "agent-rally.fact.v1",
        "event_id": "evt_unrelated_999",
        "seq": 1,
        "thread_id": "thr_unrelated",
        "kind": "decision",
        "tool": "codex",
        "role": null,
        "subject": "unrelated repo decision",
        "scope": [],
        "created_at": "2026-05-28T12:00:00Z",
        "summary": null,
        "evidence": [],
        "target": null,
        "ref_id": null,
        "status": null,
        "severity": null,
        "uri": null,
        "session": null,
    })
    .to_string();
    fs::write(
        unrelated_dir.join("changes.jsonl"),
        format!("{unrelated_fact}\n"),
    )
    .unwrap();

    // First migrate-legacy run.
    let first = workspace.json(&["migrate-legacy", "--json"]);
    assert!(
        first["ok"].as_bool().unwrap_or(false),
        "migrate-legacy must return ok:true on first run"
    );
    let migrated = first["data"]["migrate-legacy"]["facts_migrated"]
        .as_u64()
        .unwrap_or(0);
    assert_eq!(migrated, 1, "first run must migrate exactly 1 fact");
    assert_eq!(
        first["data"]["migrate-legacy"]["facts_skipped_existing"]
            .as_u64()
            .unwrap_or(99),
        0,
        "no facts should be skipped on first run"
    );

    // Verify the fact appears in recent. The migrated legacy fact carries an
    // OLD `created_at` (its original timestamp), so recency-decay archives it
    // out of the default `recent` view once it is past the archive floor
    // (~14d at the default 48h half-life). It is still losslessly retrievable
    // via `recent --include-archived` — the documented retrieval path.
    let recent = workspace.json(&["recent", "--include-archived", "--json"]);
    assert!(
        recent["data"]["recent"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["fact"]["event_id"].as_str() == Some("evt_migrate_test_001")),
        "migrated fact must appear in recent --include-archived after first run"
    );

    // Unrelated fact must NOT appear (different slug).
    assert!(
        !recent["data"]["recent"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["fact"]["event_id"].as_str() == Some("evt_unrelated_999")),
        "unrelated-slug fact must NOT be migrated"
    );

    // Second migrate-legacy run: idempotent.
    let second = workspace.json(&["migrate-legacy", "--json"]);
    assert_eq!(
        second["data"]["migrate-legacy"]["facts_migrated"]
            .as_u64()
            .unwrap_or(99),
        0,
        "second run must migrate 0 facts (already in ledger)"
    );
    assert_eq!(
        second["data"]["migrate-legacy"]["facts_skipped_existing"]
            .as_u64()
            .unwrap_or(0),
        1,
        "second run must count 1 skipped-existing"
    );

    // Legacy file untouched (non-destructive migrator).
    assert!(
        legacy_file.exists(),
        "migrate-legacy must not delete the legacy file"
    );
}

// =============================================================================
// B13 tests: produces/depends round-trip, receipt links a handoff, check ci
// =============================================================================

/// B13-1: `rally say claim --produces`/`--depends` round-trips through the fact.
///
/// The markers are encoded as `produces:<x>` / `depends:<x>` in the fact's
/// `evidence` array.  This test verifies the claim is readable back from the
/// room with both markers present.
#[test]
fn b13_produces_depends_round_trip_on_claim() {
    let workspace = Workspace::new("b13-produces-depends");

    let claim = workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "claude_code:01",
        "--subject",
        "implement auth module",
        // `--produces`/`--depends` are contract markers in evidence, not a
        // reservation: the claim still has to name the resource it holds.
        "--path",
        "src/auth.rs",
        "--produces",
        "src/auth.rs",
        "--produces",
        "src/auth/token.rs",
        "--depends",
        "src/config.rs",
    ]);
    assert_eq!(claim["schema"], "agent-rally.command.say.v1");
    let claim_id = claim["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    // Read back via room and verify evidence markers are present.
    let room = workspace.json(&["room", "--json"]);
    let claims = room["data"]["room"]["active_claims"].as_array().unwrap();
    let stored_claim = claims
        .iter()
        .find(|c| c["event_id"].as_str() == Some(claim_id))
        .expect("claim must appear in active_claims");

    let evidence: Vec<&str> = stored_claim["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e.as_str())
        .collect();

    assert!(
        evidence.contains(&"produces:src/auth.rs"),
        "evidence must contain produces:src/auth.rs; got: {:?}",
        evidence
    );
    assert!(
        evidence.contains(&"produces:src/auth/token.rs"),
        "evidence must contain produces:src/auth/token.rs; got: {:?}",
        evidence
    );
    assert!(
        evidence.contains(&"depends:src/config.rs"),
        "evidence must contain depends:src/config.rs; got: {:?}",
        evidence
    );
}

/// B13-2: a receipt fact links to a handoff and closes it from `open_handoffs`.
///
/// The 2-hop chain is: handoff → receipt → (handoff closed).
/// The receipt is emitted via `rally say receipt --ref <handoff-id>`.
#[test]
fn b13_receipt_links_handoff_and_closes_it() {
    let workspace = Workspace::new("b13-receipt-links-handoff");

    // Emit a handoff.
    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "codex:01",
        "--target",
        "claude_code:01",
        "--subject",
        "please review auth module",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    // Verify handoff is open.
    let room_before = workspace.json(&["room", "--json"]);
    assert!(
        room_before["data"]["room"]["open_handoffs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["event_id"].as_str() == Some(handoff_id)),
        "handoff must be open before receipt"
    );

    // Emit a receipt referencing the handoff.
    let receipt = workspace.json(&[
        "say",
        "receipt",
        "--json",
        "--tool",
        "claude_code:01",
        "--subject",
        "acknowledged auth review request",
        "--ref",
        handoff_id,
        "--summary",
        "started reviewing the auth module",
    ]);
    assert_eq!(receipt["schema"], "agent-rally.command.say.v1");
    let receipt_id = receipt["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    assert!(!receipt_id.is_empty(), "receipt must have a valid event_id");

    // The receipt's ref must point to the handoff.
    assert_eq!(
        receipt["data"]["say"]["fact"]["ref"].as_str(),
        Some(handoff_id),
        "receipt ref must equal the handoff event_id"
    );
    assert_eq!(
        receipt["data"]["say"]["fact"]["kind"].as_str(),
        Some("receipt"),
        "fact kind must be 'receipt'"
    );

    // Verify the handoff is now closed (removed from open_handoffs).
    let room_after = workspace.json(&["room", "--json"]);
    let open_handoffs = room_after["data"]["room"]["open_handoffs"]
        .as_array()
        .unwrap();
    assert!(
        !open_handoffs
            .iter()
            .any(|f| f["event_id"].as_str() == Some(handoff_id)),
        "handoff must be closed after receipt"
    );
}

/// B13-3a: `rally check ci --strict` exits 0 when the room is clean.
#[test]
fn b13_check_ci_strict_exits_zero_clean_room() {
    let workspace = Workspace::new("b13-check-ci-clean");

    // No blockers, no unsatisfied depends, no old handoffs — room is clean.
    workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "codex:01",
        "--subject",
        "clean room claim",
        "--path",
        "src/lib.rs",
    ]);

    let (result, output) = workspace.json_with_status(&["check-ci", "--json", "--strict"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "check-ci --strict must exit 0 on a clean room; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(result["schema"], "agent-rally.command.check-ci.v1");
    assert_eq!(result["data"]["check-ci"]["pass"], true);
    assert_eq!(
        result["data"]["check-ci"]["offenders"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

/// B13-3b: `rally check ci --strict` exits 4 with an unresolved blocker.
#[test]
fn b13_check_ci_strict_exits_4_with_unresolved_blocker() {
    let workspace = Workspace::new("b13-check-ci-blocker");

    let blocker = workspace.json(&[
        "say",
        "blocker",
        "--json",
        "--tool",
        "codex:01",
        "--subject",
        "CI pipeline broken",
    ]);
    let blocker_id = blocker["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    let (result, output) = workspace.json_with_status(&["check-ci", "--json", "--strict"]);
    assert_eq!(
        output.status.code(),
        Some(4),
        "check-ci --strict must exit 4 when an unresolved blocker exists; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(result["data"]["check-ci"]["pass"], false);
    let offenders = result["data"]["check-ci"]["offenders"].as_array().unwrap();
    assert!(
        offenders
            .iter()
            .any(|o| o["code"] == "unresolved-blocker" && o["fact_id"] == blocker_id),
        "offenders must include the unresolved blocker; got: {:?}",
        offenders
    );
}

/// B13-3c: `rally check ci --strict` exits 4 with a dep-not-met offender.
///
/// A claim with `depends:src/config.rs` is an offender when no fact in the
/// room carries `produces:src/config.rs` in its evidence.
#[test]
fn b13_check_ci_strict_exits_4_with_dep_not_met() {
    let workspace = Workspace::new("b13-check-ci-dep-not-met");

    // A claim with an unsatisfied depends.
    workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "codex:01",
        "--subject",
        "auth impl",
        "--path",
        "src/auth.rs",
        "--depends",
        "src/config.rs",
    ]);

    let (result, output) = workspace.json_with_status(&["check-ci", "--json", "--strict"]);
    assert_eq!(
        output.status.code(),
        Some(4),
        "check-ci --strict must exit 4 with an unsatisfied dependency; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(result["data"]["check-ci"]["pass"], false);
    let offenders = result["data"]["check-ci"]["offenders"].as_array().unwrap();
    assert!(
        offenders.iter().any(|o| o["code"] == "dep-not-met"),
        "offenders must include a dep-not-met entry; got: {:?}",
        offenders
    );

    // Satisfying the dep removes the offender.
    workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "claude_code:01",
        "--subject",
        "config module done",
        "--evidence",
        "produces:src/config.rs",
    ]);

    let (result2, output2) = workspace.json_with_status(&["check-ci", "--json", "--strict"]);
    // The dep-not-met offender is gone; the blocker list is also empty.
    // (active_claims may still include the original claim with depends marker,
    //  but now produces:src/config.rs is in the room so it is satisfied.)
    let offenders2 = result2["data"]["check-ci"]["offenders"].as_array().unwrap();
    assert!(
        !offenders2.iter().any(|o| o["code"] == "dep-not-met"),
        "dep-not-met offender must be gone after a produces fact is emitted; got: {:?} (exit: {})",
        offenders2,
        output2.status.code().unwrap_or(-1)
    );
}

/// B13-4: `rally check ci --help` exits 0.
#[test]
fn b13_check_ci_help_exits_zero() {
    let workspace = Workspace::new("b13-check-ci-help");
    let output = workspace.output(&["check-ci", "--help"]);
    assert!(
        output.status.success(),
        "check-ci --help must exit 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("strict") || stdout.contains("CI"),
        "help text must mention --strict; got: {stdout}"
    );
}
// #6 Source-grounding integration tests
// =========================================================================

/// claim→artifact with unchanged file: expect grounded:false risk and ungrounded-artifact subject.
/// claim→artifact with changed file: no grounded:false risk.
#[test]
fn advisory_6_source_grounding_unchanged_file_flags_ungrounded_artifact() {
    let workspace = Workspace::new("advisory-6-unchanged");

    // Create a source file.
    let src = workspace.cwd.join("mylib.rs");
    fs::write(&src, b"fn placeholder() {}").unwrap();

    // claim with --path pointing to mylib.rs
    let claim = workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "test-agent",
        "--subject",
        "working on mylib",
        "--path",
        "mylib.rs",
    ]);
    assert!(claim["ok"].as_bool().unwrap_or(false), "claim must succeed");
    let claim_id = claim["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Post artifact WITHOUT modifying mylib.rs (unchanged → ungrounded).
    let artifact = workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "test-agent",
        "--subject",
        "done with mylib",
        "--ref",
        &claim_id,
    ]);
    assert!(
        artifact["ok"].as_bool().unwrap_or(false),
        "artifact must succeed"
    );

    // Room must have a risk fact with subject containing "ungrounded-artifact"
    // and scope containing "grounded:false".
    let room = workspace.json(&["room", "--json"]);
    let risks = room["data"]["room"]["current_risks"].as_array().unwrap();
    let ungrounded: Vec<_> = risks
        .iter()
        .filter(|r| {
            r["subject"]
                .as_str()
                .unwrap_or("")
                .contains("ungrounded-artifact")
        })
        .collect();
    assert!(
        !ungrounded.is_empty(),
        "expected ungrounded-artifact risk fact; risks: {:?}",
        risks
            .iter()
            .map(|r| r["subject"].as_str().unwrap_or(""))
            .collect::<Vec<_>>()
    );
    let scope = ungrounded[0]["scope"].as_array().unwrap();
    assert!(
        scope.iter().any(|s| s.as_str() == Some("grounded:false")),
        "risk scope must contain grounded:false; scope: {:?}",
        scope
    );
    assert_eq!(
        ungrounded[0]["severity"].as_str().unwrap_or(""),
        "warn",
        "risk severity must be warn"
    );
}

#[test]
fn advisory_6_source_grounding_changed_file_does_not_flag() {
    let workspace = Workspace::new("advisory-6-changed");

    let src = workspace.cwd.join("changed.rs");
    fs::write(&src, b"fn before() {}").unwrap();

    let claim = workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "test-agent",
        "--subject",
        "working on changed",
        "--path",
        "changed.rs",
    ]);
    let claim_id = claim["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Modify the file before posting the artifact.
    fs::write(&src, b"fn after_modification() {}").unwrap();

    let artifact = workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "test-agent",
        "--subject",
        "done with changed",
        "--ref",
        &claim_id,
    ]);
    assert!(
        artifact["ok"].as_bool().unwrap_or(false),
        "artifact must succeed"
    );

    let room = workspace.json(&["room", "--json"]);
    let risks = room["data"]["room"]["current_risks"].as_array().unwrap();
    let ungrounded: Vec<_> = risks
        .iter()
        .filter(|r| {
            r["subject"]
                .as_str()
                .unwrap_or("")
                .contains("ungrounded-artifact")
        })
        .collect();
    assert!(
        ungrounded.is_empty(),
        "changed file must NOT produce ungrounded-artifact risk; risks: {:?}",
        ungrounded
    );
}

// =========================================================================
// #8 Ripple detector integration test
// =========================================================================

/// Ripple alert fires when a changed file's pub fn is referenced by a peer claim's file.
#[test]
fn advisory_8_ripple_alert_fires_on_pub_sig_change_affecting_peer_claim() {
    let workspace = Workspace::new("advisory-8-ripple");

    // Set up source structure.
    fs::create_dir_all(workspace.cwd.join("src")).unwrap();
    fs::create_dir_all(workspace.cwd.join("consumer")).unwrap();

    let provider = workspace.cwd.join("src/provider.rs");
    fs::write(&provider, b"pub fn shared_api() -> i32 { 0 }").unwrap();

    let consumer = workspace.cwd.join("consumer/main.rs");
    fs::write(&consumer, b"let x = shared_api();").unwrap();

    // peer-tool claims consumer/main.rs
    let peer_claim = workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "peer-tool",
        "--subject",
        "peer owns consumer",
        "--path",
        "consumer/main.rs",
    ]);
    assert!(peer_claim["ok"].as_bool().unwrap_or(false));
    let peer_claim_id = peer_claim["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap()
        .to_string();

    // my-tool claims src/provider.rs
    let my_claim = workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "my-tool",
        "--subject",
        "my-tool owns provider",
        "--path",
        "src/provider.rs",
    ]);
    assert!(my_claim["ok"].as_bool().unwrap_or(false));
    let my_claim_id = my_claim["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Modify src/provider.rs (so grounding sees it as changed).
    fs::write(
        &provider,
        b"pub fn shared_api() -> i32 { 1 } pub fn new_fn() {}",
    )
    .unwrap();

    // my-tool posts artifact closing its claim (ref → my_claim_id).
    let artifact = workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "my-tool",
        "--subject",
        "provider updated",
        "--ref",
        &my_claim_id,
    ]);
    assert!(
        artifact["ok"].as_bool().unwrap_or(false),
        "artifact must succeed"
    );

    // Room must have a ripple-alert risk fact targeting peer-tool.
    let room = workspace.json(&["room", "--json"]);
    let risks = room["data"]["room"]["current_risks"].as_array().unwrap();
    let ripple: Vec<_> = risks
        .iter()
        .filter(|r| r["subject"].as_str().unwrap_or("").contains("ripple-alert"))
        .collect();
    assert!(
        !ripple.is_empty(),
        "expected ripple-alert risk fact; risks: {:?}",
        risks
            .iter()
            .map(|r| r["subject"].as_str().unwrap_or(""))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        ripple[0]["severity"].as_str().unwrap_or(""),
        "warn",
        "ripple-alert severity must be warn"
    );
    assert!(
        ripple[0]["subject"]
            .as_str()
            .unwrap_or("")
            .contains("peer-tool"),
        "ripple-alert subject must name the affected peer; got: {:?}",
        ripple[0]["subject"]
    );

    // Suppress unused variable warning for peer_claim_id.
    let _ = peer_claim_id;
}

// =========================================================================
// #9 Tier-fit advisory integration tests
// =========================================================================

/// tier-fit --help exits 0.
#[test]
fn advisory_9_tier_fit_help_exits_zero() {
    let workspace = Workspace::new("advisory-9-help");
    let output = workspace.output(&["check", "tier-fit", "--help"]);
    assert!(
        output.status.success(),
        "rally check tier-fit --help must exit 0; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Without a calibration fact, tier-fit returns neutral no_calibration status.
#[test]
fn advisory_9_tier_fit_no_calibration_returns_neutral() {
    let workspace = Workspace::new("advisory-9-no-cal");
    let result = workspace.json(&[
        "check",
        "tier-fit",
        "--json",
        "--role",
        "executor",
        "--proposed-tier",
        "opus",
    ]);
    assert!(
        result["ok"].as_bool().unwrap_or(false),
        "tier-fit must succeed (advisory)"
    );
    let status = result["data"]["check"]["tier_fit"]["status"]
        .as_str()
        .unwrap_or("");
    assert_eq!(
        status, "no_calibration",
        "must return no_calibration when no fact present"
    );
}

/// With a calibration fact, mismatch emits a tier_mismatch finding.
#[test]
fn advisory_9_tier_fit_mismatch_emits_finding_vs_calibration() {
    let workspace = Workspace::new("advisory-9-mismatch");

    // Post a tier-calibration decision fact.
    workspace.json(&[
        "say",
        "decision",
        "--json",
        "--tool",
        "lead",
        "--subject",
        "tier-calibration",
        "--scope",
        "tier-calibration",
        "--summary",
        "role:executor=cheapest:sonnet",
    ]);

    let result = workspace.json(&[
        "check",
        "tier-fit",
        "--json",
        "--role",
        "executor",
        "--proposed-tier",
        "opus",
    ]);
    assert!(result["ok"].as_bool().unwrap_or(false));
    let status = result["data"]["check"]["tier_fit"]["status"]
        .as_str()
        .unwrap_or("");
    assert_eq!(
        status, "mismatch",
        "must be mismatch when proposed tier != calibrated cheapest"
    );
    let finding_code = result["data"]["check"]["tier_fit"]["finding"]["code"]
        .as_str()
        .unwrap_or("");
    assert_eq!(finding_code, "tier_mismatch");
    let finding_severity = result["data"]["check"]["tier_fit"]["finding"]["severity"]
        .as_str()
        .unwrap_or("");
    assert_eq!(
        finding_severity, "info",
        "tier mismatch is advisory info, not blocking"
    );
}

/// With a matching tier, tier-fit returns ok.
#[test]
fn advisory_9_tier_fit_ok_when_matching_calibration() {
    let workspace = Workspace::new("advisory-9-ok");

    workspace.json(&[
        "say",
        "decision",
        "--json",
        "--tool",
        "lead",
        "--subject",
        "tier-calibration",
        "--scope",
        "tier-calibration",
        "--summary",
        "role:executor=cheapest:sonnet",
    ]);

    let result = workspace.json(&[
        "check",
        "tier-fit",
        "--json",
        "--role",
        "executor",
        "--proposed-tier",
        "sonnet",
    ]);
    assert!(result["ok"].as_bool().unwrap_or(false));
    let status = result["data"]["check"]["tier_fit"]["status"]
        .as_str()
        .unwrap_or("");
    assert_eq!(status, "ok");
}

/// B-whoami smoke test: `rally whoami --json` exits 0 and returns repo_root + build_id.
///
/// Fields are nested under `data.whoami`, matching the JSON envelope contract.
#[test]
fn rally_whoami_json_exits_zero_and_returns_identity() {
    let workspace = Workspace::new("rally-whoami");

    let result = workspace.json(&["whoami", "--json"]);
    assert!(
        result["ok"].as_bool().unwrap_or(false),
        "whoami must return ok:true; got: {result}"
    );

    let whoami = &result["data"]["whoami"];
    let repo_root = whoami["repo_root"].as_str().unwrap_or("");
    assert!(!repo_root.is_empty(), "repo_root must be non-empty");
    let repo_id = whoami["repo_id"].as_str().unwrap_or("");
    assert!(!repo_id.is_empty(), "repo_id must be non-empty");
    let room_id = whoami["room_id"].as_str().unwrap_or("");
    assert!(!room_id.is_empty(), "room_id must be non-empty");

    let build_id = whoami["build_id"].as_str().unwrap_or("");
    assert!(!build_id.is_empty(), "build_id must be non-empty");
    assert!(
        build_id.contains('+'),
        "build_id must be <version>+<hash>; got: {build_id}"
    );

    // cwd and worktree must also be present and non-empty.
    let cwd = whoami["cwd"].as_str().unwrap_or("");
    assert!(!cwd.is_empty(), "cwd must be non-empty");
    let worktree = whoami["worktree"].as_str().unwrap_or("");
    assert!(!worktree.is_empty(), "worktree must be non-empty");
}

/// `repo_id` is the stable repo identity, not the active engagement label.
#[test]
fn rally_whoami_repo_id_uses_manifest_not_active_engagement() {
    let workspace = Workspace::new("rally-whoami-repo-id");
    let rally_dir = workspace.cwd.join(".rally");
    fs::create_dir_all(&rally_dir).unwrap();
    fs::write(
        rally_dir.join("manifest.json"),
        r#"{"schema":"agent-rally.manifest.v1","repo":"agent-rally-point"}"#,
    )
    .unwrap();
    // Use a non-reserved engagement label: `test` is a reserved fixture
    // engagement that live sessions intentionally redirect away from (so
    // production facts never leak into the committed test.jsonl segment).
    // This test's actual subject is repo_id-from-manifest, so any normal
    // engagement label serves the scaffolding.
    fs::write(rally_dir.join("active-engagement"), "sprint-9\n").unwrap();

    let result = workspace.json(&["whoami", "--json"]);
    assert!(result["ok"].as_bool().unwrap_or(false));
    let whoami = &result["data"]["whoami"];
    assert_eq!(
        whoami["repo_id"].as_str().unwrap_or(""),
        "agent-rally-point"
    );
    assert_eq!(whoami["room_id"].as_str().unwrap_or(""), "sprint-9");
}

/// B-whoami: --tool flag is echoed back in the output.
#[test]
fn rally_whoami_with_tool_reflects_tool_in_output() {
    let workspace = Workspace::new("rally-whoami-tool");

    let enter = workspace.json(&["enter", "--json", "--tool", "claude_code:01"]);
    let lead_epoch = enter["data"]["lead_context"]["lead_epoch"]
        .as_i64()
        .expect("enter should expose lead_epoch");
    let ack = workspace.json(&["ack", "--json", "--tool", "claude_code:01"]);
    assert_eq!(ack["data"]["ack"]["acknowledged"], true);

    let result = workspace.json(&["whoami", "--json", "--tool", "claude_code:01"]);
    assert!(result["ok"].as_bool().unwrap_or(false));

    let whoami = &result["data"]["whoami"];
    let tool = whoami["tool"].as_str().unwrap_or("");
    assert_eq!(tool, "claude_code:01", "tool must be echoed back");
    assert_eq!(whoami["acknowledged"], true);
    let lead_context = &whoami["lead_context"];
    assert_eq!(lead_context["current_lead"], "claude_code:01");
    assert_eq!(lead_context["lead_epoch"], lead_epoch);
    assert_eq!(lead_context["self_role"], "lead");
    assert_eq!(lead_context["self_is_lead"], true);
    assert_eq!(lead_context["self_acknowledged"], true);
    assert_eq!(lead_context["current_lead_acknowledged"], true);
}

#[test]
fn rally_owners_dirty_maps_dirty_path_to_claim_session() {
    if !git_available() {
        return;
    }
    let workspace = real_repo_workspace("rally-owners-dirty");
    let src_dir = workspace.cwd.join("src");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("lib.rs"), "pub fn value() -> i32 { 1 }\n").unwrap();
    fixture_git(&workspace.cwd, &["add", "src/lib.rs"]);
    fixture_git(&workspace.cwd, &["commit", "-q", "-m", "add lib"]);

    let claim = workspace.json(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "codex:worker-01",
        "--subject",
        "work on lib",
        "--path",
        "src/lib.rs",
    ]);
    let claim_id = claim["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap()
        .to_string();
    let from_session_id = claim["data"]["say"]["fact"]["from_session_id"]
        .as_str()
        .expect("claim must be stamped with authoring session id")
        .to_string();

    fs::write(src_dir.join("lib.rs"), "pub fn value() -> i32 { 2 }\n").unwrap();

    let owners = workspace.json(&["owners", "--dirty", "--json"]);
    assert_eq!(owners["schema"], "agent-rally.command.owners.v1");
    let dirty = owners["data"]["owners"]["dirty"].as_array().unwrap();
    let row = dirty
        .iter()
        .find(|row| row["path"] == "src/lib.rs" && row["claim_id"] == claim_id)
        .unwrap_or_else(|| panic!("dirty owner row missing; body={owners:#}"));
    assert_eq!(row["owner_tool"], "codex:worker-01");
    assert_eq!(row["from_session_id"], from_session_id);
    assert_eq!(row["owner_status"], "active");
    assert_eq!(row["lease_expired"], false);
    assert_eq!(row["is_owner_live"], true);
}

#[test]
fn same_tool_sibling_session_cannot_claim_owned_path() {
    let workspace = Workspace::new("session-scoped-claim-admission");
    let claim = |session: &str, subject: &str| {
        Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&workspace.cwd)
            .env("HOME", &workspace.home)
            .env("RALLY_NO_WORKTREE", "1")
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITHUB_RUN_ID")
            .env("RALLY_SESSION_ID", session)
            .args([
                "say",
                "claim",
                "--json",
                "--tool",
                "codex:shared",
                "--subject",
                subject,
                "--path",
                "src/session-owned.rs",
            ])
            .output()
            .expect("spawn rally claim")
    };

    let owner = claim("session-owner", "owner claim");
    assert!(
        owner.status.success(),
        "owner claim failed: {}",
        String::from_utf8_lossy(&owner.stderr)
    );
    let sibling = claim("session-sibling", "sibling claim");
    assert!(
        !sibling.status.success(),
        "same-tool sibling must not bypass exclusive claim authority"
    );
    let body: Value = serde_json::from_slice(&sibling.stdout)
        .expect("claim conflict must use the typed JSON error envelope");
    assert_eq!(body["command"], "partial_commit");
    assert_eq!(body["ok"], false);
    let warning = body["data"]["warning"]["message"]
        .as_str()
        .expect("partial commit must expose its warning message");
    assert!(
        warning.contains("claim conflict"),
        "failure must identify the existing claim: {body:#}"
    );
}

#[test]
fn session_ensure_mints_or_reuses_one_parent_lease_with_truthful_capabilities() {
    let workspace = Workspace::new("session-ensure-lease");

    let minted_output = workspace.output_without_session(&[
        "session",
        "ensure",
        "--json",
        "--tool",
        "codex:shared",
        "--adapter",
        "codex",
        "--strict",
        "--native-hook",
        "--lifecycle-close",
        "--live-delivery",
    ]);
    assert!(
        minted_output.status.success(),
        "session ensure failed: {}",
        String::from_utf8_lossy(&minted_output.stderr)
    );
    let minted: Value = serde_json::from_slice(&minted_output.stdout).unwrap();
    assert_matches_schema("agent-rally.command.session.v1.json", &minted);
    let lease = &minted["data"]["session"]["lease"];
    assert_eq!(minted["data"]["session"]["action"], "ensure");
    assert_eq!(lease["reused"], false);
    assert_eq!(lease["capabilities"]["identity"], "enforced");
    assert_eq!(lease["capabilities"]["visibility"], "enforced");
    assert_eq!(lease["capabilities"]["blocking"], "advisory");
    assert_eq!(lease["capabilities"]["atomic_claims"], "enforced");
    assert_eq!(lease["capabilities"]["lifecycle_close"], "enforced");
    assert_eq!(lease["capabilities"]["delivery"], "enforced");
    assert_eq!(
        minted["data"]["session"]["environment"]["RALLY_SESSION_ID"],
        lease["raw_session_id"]
    );
    assert!(
        minted["data"]["session"]["environment"]["RALLY_SESSION_CLOSE_TOKEN"]
            .as_str()
            .is_some_and(|token| !token.is_empty())
    );

    let first = workspace.json(&[
        "session",
        "ensure",
        "--json",
        "--tool",
        "claude_code:shared",
        "--session-id",
        "parent-lease",
        "--adapter",
        "claude_code",
        "--strict",
        "--native-hook",
    ]);
    let started_before_refresh = workspace.json(&[
        "session",
        "current",
        "--tool",
        "claude_code:shared",
        "--json",
    ])["data"]["session"]["sessions"][0]["started_at"]
        .clone();
    let first_close_token = first["data"]["session"]["environment"]["RALLY_SESSION_CLOSE_TOKEN"]
        .as_str()
        .unwrap();
    let second = workspace.json_with_session_close_token(
        "parent-lease",
        first_close_token,
        &[
            "session",
            "ensure",
            "--json",
            "--tool",
            "claude_code:shared",
            "--session-id",
            "parent-lease",
            "--adapter",
            "claude_code",
            "--strict",
            "--native-hook",
        ],
    );
    assert_eq!(first["data"]["session"]["lease"]["reused"], true);
    assert_eq!(
        first["data"]["session"]["lease"]["session_id"],
        second["data"]["session"]["lease"]["session_id"]
    );
    let refreshed = workspace.json(&[
        "session",
        "current",
        "--tool",
        "claude_code:shared",
        "--json",
    ]);
    assert_eq!(
        refreshed["data"]["session"]["sessions"][0]["started_at"], started_before_refresh,
        "refreshing a lease must preserve its original start time"
    );
    assert_eq!(
        first["data"]["session"]["lease"]["capabilities"]["blocking"],
        "enforced"
    );

    let current = workspace.json(&["session", "current", "--json"]);
    assert_matches_schema("agent-rally.command.session.v1.json", &current);
    assert_eq!(current["data"]["session"]["action"], "current");
    assert_eq!(current["data"]["session"]["total"], 2);
    assert_eq!(current["data"]["session"]["fresh"], 2);
    assert_eq!(current["data"]["session"]["omitted"], 0);

    let history = workspace.json(&["session", "history", "--limit", "1", "--json"]);
    assert_matches_schema("agent-rally.command.session.v1.json", &history);
    assert_eq!(history["data"]["session"]["action"], "history");
    assert_eq!(history["data"]["session"]["total"], 2);
    assert_eq!(history["data"]["session"]["emitted"], 1);
    assert_eq!(history["data"]["session"]["omitted"], 1);
}

#[test]
fn session_close_releases_only_the_exact_same_tool_session_claims() {
    let workspace = Workspace::new("session-close-exact-owner");
    let parent_a = workspace.json(&[
        "session",
        "ensure",
        "--json",
        "--tool",
        "codex:shared",
        "--session-id",
        "parent-a",
    ]);
    let parent_b = workspace.json(&[
        "session",
        "ensure",
        "--json",
        "--tool",
        "codex:shared",
        "--session-id",
        "parent-b",
    ]);
    let parent_a_token = parent_a["data"]["session"]["environment"]["RALLY_SESSION_CLOSE_TOKEN"]
        .as_str()
        .unwrap();
    let _parent_b_token = parent_b["data"]["session"]["environment"]["RALLY_SESSION_CLOSE_TOKEN"]
        .as_str()
        .unwrap();
    let owner = workspace.json_with_session(
        "parent-a",
        &[
            "say",
            "claim",
            "--json",
            "--tool",
            "codex:shared",
            "--subject",
            "session A owns A",
            "--path",
            "src/a.rs",
        ],
    );
    let sibling = workspace.json_with_session(
        "parent-b",
        &[
            "say",
            "claim",
            "--json",
            "--tool",
            "codex:shared",
            "--subject",
            "session B owns B",
            "--path",
            "src/b.rs",
        ],
    );
    let cross_engagement_output = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_NO_WORKTREE", "1")
        .env("RALLY_ENGAGEMENT", "session-close-other-engagement")
        .env("RALLY_SESSION_ID", "parent-a")
        // Every other subprocess in this test goes through a `Workspace`
        // helper that strips these two. This raw `Command` did not, so on
        // GitHub Actions (where both are always set) `EndpointInputs::from_env`
        // resolved this claim's identity via the higher-precedence Cloud
        // source (`cloud:github-actions:<run-id>`) instead of the Managed
        // source `RALLY_SESSION_ID=parent-a` was asking for — landing it on a
        // *different* `from_session_id` than every other "parent-a" write in
        // this test, including the session close it's meant to be released
        // by. Confirmed by local repro: `GITHUB_ACTIONS=true GITHUB_RUN_ID=1
        // cargo test session_close_releases_only_the_exact_same_tool_session_claims`
        // reproduces the exact CI failure (released [owner] instead of
        // [owner, cross_engagement]) without this strip.
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITHUB_RUN_ID")
        .args([
            "say",
            "claim",
            "--json",
            "--tool",
            "codex:shared",
            "--subject",
            "session A owns a cross-engagement path",
            "--path",
            "src/cross-engagement.rs",
        ])
        .output()
        .unwrap();
    assert!(
        cross_engagement_output.status.success(),
        "cross-engagement claim failed: {}",
        String::from_utf8_lossy(&cross_engagement_output.stderr)
    );
    let cross_engagement: Value = serde_json::from_slice(&cross_engagement_output.stdout).unwrap();
    let owner_id = owner["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    let sibling_id = sibling["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    let cross_engagement_id = cross_engagement["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap();

    let (unauthorized_close, unauthorized_output) = workspace.json_with_status_and_session(
        "parent-a",
        &["session", "close", "--json", "--tool", "codex:shared"],
    );
    assert!(!unauthorized_output.status.success());
    assert!(
        unauthorized_close["error"]
            .as_str()
            .unwrap()
            .contains("RALLY_SESSION_CLOSE_TOKEN")
    );
    let still_owned = workspace.json(&["room", "--json"]);
    assert!(
        still_owned["data"]["room"]["active_claims"]
            .as_array()
            .unwrap()
            .iter()
            .any(|claim| claim["event_id"] == owner_id),
        "an unauthenticated close must not release the victim claim"
    );

    let close = workspace.json_with_session_close_token(
        "parent-a",
        parent_a_token,
        &["session", "close", "--json", "--tool", "codex:shared"],
    );
    assert_matches_schema("agent-rally.command.session.v1.json", &close);
    assert_eq!(close["data"]["session"]["action"], "close");
    let mut expected_released = vec![owner_id, cross_engagement_id];
    expected_released.sort();
    assert_eq!(
        close["data"]["session"]["released_claim_ids"],
        json!(expected_released)
    );
    assert_eq!(close["data"]["session"]["close_fact"]["kind"], "session");
    assert_matches_schema(
        "agent-rally.fact.v1.json",
        &close["data"]["session"]["close_fact"],
    );

    let room = workspace.json(&["room", "--json"]);
    let active = room["data"]["room"]["active_claims"].as_array().unwrap();
    assert_eq!(active.len(), 1, "only the sibling claim should survive");
    assert_eq!(active[0]["event_id"], sibling_id);
    assert_eq!(
        active[0]["from_session_id"],
        sibling["data"]["say"]["fact"]["from_session_id"]
    );
    let current = workspace.json(&["session", "current", "--json"]);
    assert_eq!(current["data"]["session"]["total"], 1);
    assert_eq!(
        current["data"]["session"]["sessions"][0]["session_id"],
        sibling["data"]["say"]["fact"]["from_session_id"]
    );
    let history = workspace.json(&["session", "history", "--tool", "codex:shared", "--json"]);
    assert_eq!(history["data"]["session"]["total"], 3);
    assert_eq!(
        history["data"]["session"]["transitions"][0]["state"],
        "closed"
    );

    let close_again = workspace.json_with_session_close_token(
        "parent-a",
        parent_a_token,
        &["session", "close", "--json", "--tool", "codex:shared"],
    );
    assert_eq!(
        close_again["data"]["session"]["close_fact"]["event_id"],
        close["data"]["session"]["close_fact"]["event_id"]
    );
    let history_after_retry =
        workspace.json(&["session", "history", "--tool", "codex:shared", "--json"]);
    assert_eq!(history_after_retry["data"]["session"]["total"], 3);

    let reuse = workspace.output(&[
        "session",
        "ensure",
        "--json",
        "--tool",
        "codex:shared",
        "--session-id",
        "parent-a",
    ]);
    assert_eq!(reuse.status.code(), Some(2));
    let reuse_error: Value = serde_json::from_slice(&reuse.stderr).unwrap();
    assert!(
        reuse_error["error"]
            .as_str()
            .unwrap()
            .contains("already closed")
    );

    let post_close = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_NO_WORKTREE", "1")
        .env("RALLY_SESSION_ID", "parent-a")
        // See the cross-engagement claim above: `say` derives from_session_id
        // from the live environment, and on GitHub Actions the ambient cloud
        // signals otherwise outrank RALLY_SESSION_ID, aiming this write at a
        // session identity the close never touched.
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITHUB_RUN_ID")
        .args([
            "say",
            "claim",
            "--json",
            "--tool",
            "codex:shared",
            "--subject",
            "closed lease must not claim",
            "--path",
            "src/after-close.rs",
        ])
        .output()
        .unwrap();
    assert_eq!(post_close.status.code(), Some(2));
    let post_close_error: Value = serde_json::from_slice(&post_close.stderr).unwrap();
    assert!(
        post_close_error["error"]
            .as_str()
            .unwrap()
            .contains("is closed")
    );

    let post_close_artifact = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_NO_WORKTREE", "1")
        .env("RALLY_SESSION_ID", "parent-a")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITHUB_RUN_ID")
        .args([
            "say",
            "artifact",
            "--json",
            "--tool",
            "codex:shared",
            "--subject",
            "closed lease must not author any fact",
        ])
        .output()
        .unwrap();
    assert_eq!(post_close_artifact.status.code(), Some(2));
    let post_close_artifact_error: Value =
        serde_json::from_slice(&post_close_artifact.stderr).unwrap();
    assert!(
        post_close_artifact_error["error"]
            .as_str()
            .unwrap()
            .contains("is closed")
    );
}

#[test]
fn ordinary_command_restarts_coordinator_once_in_approved_room() {
    let workspace = Workspace::new("ordinary-autostart");
    // The harness opts every command out of autostart; this one opts back in.
    let ordinary = |workspace: &Workspace| {
        let output = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&workspace.cwd)
            .env("HOME", &workspace.home)
            .env("RALLY_NO_WORKTREE", "1")
            .env("RALLY_DAEMON_AUTOSTART", "1")
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITHUB_RUN_ID")
            .args(["room", "--json"])
            .output()
            .expect("run rally room");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let daemon_live = |workspace: &Workspace| {
        workspace.json(&["daemon", "status", "--json"])["data"]["daemon"]["live"] == true
    };
    let wait_live = |workspace: &Workspace, want: bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while daemon_live(workspace) != want && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
        }
        daemon_live(workspace) == want
    };
    // An unapproved room never starts a coordinator on its own.
    ordinary(&workspace);
    thread::sleep(Duration::from_secs(2));
    assert!(
        !daemon_live(&workspace),
        "unapproved room must not start a coordinator"
    );
    assert!(!workspace.cwd.join(".rally/rallyd.autostart").exists());

    let plan = workspace.json(&["setup", "--component", "coordinator", "--json"]);
    let plan_id = plan["data"]["setup"]["plan"]["plan_id"].as_str().unwrap();
    workspace.json(&[
        "setup",
        "--component",
        "coordinator",
        "--apply",
        "--approve-plan",
        plan_id,
        "--json",
    ]);
    let stopped = workspace.json(&["daemon", "stop", "--json"]);
    assert_eq!(stopped["data"]["daemon"]["live"], false);

    // The coordinator is down in an approved room: the next ordinary command
    // starts exactly one, detached, and is not itself blocked.
    ordinary(&workspace);
    assert!(
        wait_live(&workspace, true),
        "ordinary command must restart the coordinator"
    );
    assert!(workspace.cwd.join(".rally/rallyd.autostart").exists());

    // Within the throttle window a crash-looping coordinator is not respawned.
    let stopped = workspace.json(&["daemon", "stop", "--json"]);
    assert_eq!(stopped["data"]["daemon"]["live"], false);
    ordinary(&workspace);
    thread::sleep(Duration::from_secs(2));
    assert!(
        !daemon_live(&workspace),
        "second start inside the throttle window"
    );
}

#[test]
fn second_fresh_session_activates_rallyd_and_current_view_has_direct_daemon_parity() {
    let workspace = Workspace::new("session-daemon-autostart");
    let ensure = |session_id: &str, tool: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&workspace.cwd)
            .env("HOME", &workspace.home)
            .env("RALLY_NO_WORKTREE", "1")
            .env("RALLY_DAEMON_AUTOSTART", "1")
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITHUB_RUN_ID")
            .args([
                "session",
                "ensure",
                "--json",
                "--tool",
                tool,
                "--session-id",
                session_id,
            ])
            .output()
            .expect("run session ensure");
        assert!(
            output.status.success(),
            "session ensure failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };

    let first = ensure("parent-a", "codex:a");
    assert_eq!(
        first["data"]["session"]["daemon"]["activation"],
        "not_needed"
    );
    let direct = workspace.json(&["session", "current", "--json"]);
    assert_eq!(direct["data"]["session"]["total"], 1);

    // Autostart requires explicit consent. Stop the approved coordinator so
    // the second lease proves automatic restart rather than reuse of setup's process.
    let plan = workspace.json(&["setup", "--component", "coordinator", "--json"]);
    let plan_id = plan["data"]["setup"]["plan"]["plan_id"].as_str().unwrap();
    let approved = workspace.json(&[
        "setup",
        "--component",
        "coordinator",
        "--apply",
        "--approve-plan",
        plan_id,
        "--json",
    ]);
    assert_eq!(approved["data"]["setup"]["state"], "ready");
    let stopped = workspace.json(&["daemon", "stop", "--json"]);
    assert_eq!(stopped["data"]["daemon"]["live"], false);

    let second = ensure("parent-b", "claude_code:b");
    assert_eq!(second["data"]["session"]["daemon"]["live"], true);
    assert!(matches!(
        second["data"]["session"]["daemon"]["activation"].as_str(),
        Some("started" | "already_running")
    ));
    let routed = workspace.json(&["session", "current", "--json"]);
    assert_eq!(routed["data"]["session"]["total"], 2);
    assert_eq!(routed["data"]["session"]["omitted"], 0);

    let stopped = workspace.json(&["daemon", "stop", "--json"]);
    assert_eq!(stopped["data"]["daemon"]["live"], false);
    let direct_again = workspace.json(&["session", "current", "--json"]);
    assert_eq!(direct_again["data"]["session"]["total"], 2);
    let routed_ids = routed["data"]["session"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["session_id"].as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    let direct_ids = direct_again["data"]["session"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["session_id"].as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    assert_eq!(routed_ids, direct_ids);
}

#[test]
fn session_close_without_a_parent_lease_refuses_to_guess() {
    let workspace = Workspace::new("session-close-no-lease");
    let output =
        workspace.output_without_session(&["session", "close", "--json", "--tool", "codex:shared"]);
    assert_eq!(output.status.code(), Some(2));
    let body: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("refusing to guess")
    );
}

// =============================================================================
// Rank-11: rally mission — room north-star + per-agent autonomy envelope
// =============================================================================

/// (a) `mission --set` then `mission` (GET) returns the text + set_by.
#[test]
fn mission_set_then_get_returns_text_and_set_by() {
    let workspace = Workspace::new("rally-mission-set-get");

    // SET
    let set_result = workspace.json(&[
        "mission",
        "--json",
        "--set",
        "ship the MVP by end of sprint",
        "--tool",
        "claude_code:01",
    ]);
    assert_eq!(set_result["ok"], true);
    assert_eq!(set_result["data"]["mission"]["action"], "set-mission");
    let seq = set_result["data"]["mission"]["fact"]["seq"]
        .as_i64()
        .unwrap_or(0);
    assert!(seq > 0, "seq must be > 0 after set");

    // GET
    let get_result = workspace.json(&["mission", "--json"]);
    assert_eq!(get_result["ok"], true);
    assert_eq!(
        get_result["data"]["mission"]["text"],
        "ship the MVP by end of sprint"
    );
    assert_eq!(get_result["data"]["mission"]["set_by"], "claude_code:01");
    assert!(
        get_result["data"]["mission"]["set_at"].is_string(),
        "set_at must be a string timestamp"
    );
}

/// (b) A second `--set` supersedes the first (latest-by-seq wins).
#[test]
fn mission_second_set_supersedes_first() {
    let workspace = Workspace::new("rally-mission-supersede");

    workspace.json(&[
        "mission",
        "--json",
        "--set",
        "old mission",
        "--tool",
        "lead:01",
    ]);
    workspace.json(&[
        "mission",
        "--json",
        "--set",
        "new mission",
        "--tool",
        "lead:01",
    ]);

    let get_result = workspace.json(&["mission", "--json"]);
    assert_eq!(get_result["ok"], true);
    assert_eq!(
        get_result["data"]["mission"]["text"], "new mission",
        "second set must supersede first"
    );
}

/// (c) The mission appears in `enter --json` output after being set.
#[test]
fn mission_appears_in_enter_json_after_set() {
    let workspace = Workspace::new("rally-mission-enter");

    // Set the mission first.
    workspace.json(&[
        "mission",
        "--json",
        "--set",
        "focus on stability",
        "--tool",
        "lead:01",
    ]);

    // Enter and check mission field.
    let enter = workspace.json(&["enter", "--json", "--tool", "claude_code:01"]);
    assert_eq!(enter["ok"], true);
    assert_eq!(
        enter["data"]["enter"]["mission"], "focus on stability",
        "mission must appear in enter output after being set"
    );
}

/// Enter output has no `mission` key when none has been set (skip_serializing_if).
#[test]
fn mission_absent_from_enter_when_unset() {
    let workspace = Workspace::new("rally-mission-absent-enter");

    let enter = workspace.json(&["enter", "--json", "--tool", "tool-x"]);
    assert_eq!(enter["ok"], true);
    assert!(
        enter["data"]["enter"]["mission"].is_null(),
        "mission must not appear in enter output when unset; got: {}",
        enter["data"]["enter"]["mission"]
    );
}

/// (d) Envelope set→get round-trips for a named agent.
#[test]
fn mission_envelope_set_then_get_round_trips() {
    let workspace = Workspace::new("rally-mission-envelope");

    // SET ENVELOPE
    let env_result = workspace.json(&[
        "mission",
        "--json",
        "--tool",
        "codex:01",
        "--may",
        "refactor within claimed files",
        "--must-check",
        "before touching shared interfaces",
    ]);
    assert_eq!(env_result["ok"], true);
    assert_eq!(env_result["data"]["mission"]["action"], "set-envelope");

    // GET: envelope must appear in envelopes array.
    let get_result = workspace.json(&["mission", "--json"]);
    assert_eq!(get_result["ok"], true);

    let envelopes = get_result["data"]["mission"]["envelopes"]
        .as_array()
        .expect("envelopes must be an array");
    let entry = envelopes
        .iter()
        .find(|e| e["agent"] == "codex:01")
        .expect("codex:01 envelope must be present");

    assert_eq!(entry["may"], "refactor within claimed files");
    assert_eq!(entry["must_check"], "before touching shared interfaces");
    assert_eq!(entry["set_by"], "codex:01");
}

/// A second envelope set for the same agent supersedes (latest-by-seq wins).
#[test]
fn mission_envelope_second_set_supersedes() {
    let workspace = Workspace::new("rally-mission-envelope-supersede");

    workspace.json(&[
        "mission",
        "--json",
        "--tool",
        "codex:01",
        "--may",
        "old autonomy",
    ]);
    workspace.json(&[
        "mission",
        "--json",
        "--tool",
        "codex:01",
        "--may",
        "new autonomy",
    ]);

    let get_result = workspace.json(&["mission", "--json"]);
    let envelopes = get_result["data"]["mission"]["envelopes"]
        .as_array()
        .expect("envelopes must be an array");
    let entry = envelopes
        .iter()
        .find(|e| e["agent"] == "codex:01")
        .expect("codex:01 envelope must be present");

    assert_eq!(
        entry["may"], "new autonomy",
        "second envelope set must supersede first"
    );
}

/// (e) Mission fact survives ledger replay: set, re-open store, confirm mission reads back.
#[test]
fn mission_fact_survives_ledger_replay() {
    let workspace = Workspace::new("rally-mission-replay");

    workspace.json(&[
        "mission",
        "--json",
        "--set",
        "survive the replay",
        "--tool",
        "lead",
    ]);

    // Re-read via room (fresh store open) — confirms segment→db replay keeps the fact.
    let room = workspace.json(&["room", "--json"]);
    assert_eq!(room["ok"], true);
    assert_eq!(
        room["data"]["mission"], "survive the replay",
        "mission must survive ledger replay and appear in room output"
    );

    // Also verify directly via mission GET (another fresh open).
    let get = workspace.json(&["mission", "--json"]);
    assert_eq!(
        get["data"]["mission"]["text"], "survive the replay",
        "mission must survive ledger replay and appear in mission GET"
    );
}

/// GET when no mission is set returns null mission and empty envelopes.
#[test]
fn mission_get_with_no_mission_set() {
    let workspace = Workspace::new("rally-mission-empty");

    let result = workspace.json(&["mission", "--json"]);
    assert_eq!(result["ok"], true);
    assert!(
        result["data"]["mission"]["text"].is_null(),
        "mission text must be null when unset"
    );
    assert_eq!(
        result["data"]["mission"]["envelopes"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(0),
        0,
        "envelopes must be empty when no envelopes have been set"
    );
}

// ---------------------------------------------------------------------------
// Enter collision diagnostics: exercise the actual command in both store modes.
// Diagnostic aliases need matching observer process + checkout stamps, or an
// explicit hook session co-observed with the inherited launcher session in
// this invocation. Neither witness gives a lease the other's claim authority.
fn enter_identity_command(
    workspace: &Workspace,
    session: &str,
    observer: Option<&str>,
    args: &[&str],
) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rally"));
    cmd.current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_DAEMON_AUTOSTART", "0")
        .env("RALLY_NO_AUTO_REAP", "1")
        .env("RALLY_SESSION_ID", session)
        .env_remove("RALLY_MANAGED_SESSION_MODE")
        .env_remove("RALLY_OBSERVER_PID")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITHUB_RUN_ID");
    if let Some(pid) = observer {
        cmd.env("RALLY_OBSERVER_PID", pid);
    }
    let output = cmd
        .args(args)
        .args(["--timeout-ms", "20000", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

const ENTER_IDENTITY_TOOL: &str = "easy-terminal:9db4bd32-65c1-4f39-8440-830ef75b64de";
const ENTER_LAUNCHER_SESSION: &str = "et-gen-test-pane-1154-15";
const ENTER_HOOK_SESSION: &str = "9db4bd32-65c1-4f39-8440-830ef75b64de";

fn enter_identity(workspace: &Workspace, session: &str, observer: Option<&str>) -> Value {
    enter_identity_command(
        workspace,
        session,
        observer,
        &["enter", "--tool", ENTER_IDENTITY_TOOL],
    )
}

fn enter_identity_risks(workspace: &Workspace) -> Vec<Value> {
    canonical_fact_rows(&workspace.cwd)
        .into_iter()
        .filter_map(|row| {
            let fact = row["payload"].clone();
            (fact["kind"] == "risk"
                && fact["subject"] == format!("duplicate-active-squad-id: {ENTER_IDENTITY_TOOL}"))
            .then_some(fact)
        })
        .collect()
}

fn assert_no_enter_collision(workspace: &Workspace, entered: &Value) {
    assert!(
        !entered["data"]["enter"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "squad-id-active"),
        "{entered}"
    );
    assert!(enter_identity_risks(workspace).is_empty());
}

#[test]
fn enter_identity_same_session_has_no_duplicate_warning() {
    let workspace = Workspace::new("enter-identity-same-session");
    let daemon = maybe_start_daemon(&workspace.cwd, &workspace.home);
    enter_identity(&workspace, ENTER_LAUNCHER_SESSION, None);
    let entered = enter_identity(&workspace, ENTER_LAUNCHER_SESSION, None);
    assert_no_enter_collision(&workspace, &entered);
    drop(daemon);
}

#[test]
fn enter_identity_launcher_then_hook_alias_has_no_duplicate_warning() {
    let workspace = Workspace::new("enter-identity-hook-alias");
    let daemon = maybe_start_daemon(&workspace.cwd, &workspace.home);
    enter_identity(&workspace, ENTER_LAUNCHER_SESSION, Some("4242"));
    // Model the hook's presence under its envelope UUID before enter.
    enter_identity_command(
        &workspace,
        ENTER_HOOK_SESSION,
        Some("4242"),
        &[
            "say",
            "lesson",
            "--tool",
            ENTER_IDENTITY_TOOL,
            "--subject",
            "hook activity",
        ],
    );
    let entered = enter_identity(&workspace, ENTER_HOOK_SESSION, Some("4242"));
    assert_no_enter_collision(&workspace, &entered);
    let sessions: BTreeSet<_> = canonical_fact_rows(&workspace.cwd)
        .into_iter()
        .filter(|r| r["payload"]["kind"] == "presence")
        .map(|r| r["payload"]["from_session_id"].clone().to_string())
        .collect();
    assert_eq!(
        sessions.len(),
        2,
        "the two lease identities must remain separate"
    );
    drop(daemon);
}

#[test]
fn enter_identity_explicit_hook_session_and_exported_launcher_are_aliases() {
    let workspace = Workspace::new("enter-identity-explicit-hook-alias");
    let daemon = maybe_start_daemon(&workspace.cwd, &workspace.home);
    enter_identity(&workspace, ENTER_LAUNCHER_SESSION, None);
    enter_identity_command(
        &workspace,
        ENTER_HOOK_SESSION,
        None,
        &[
            "say",
            "lesson",
            "--tool",
            ENTER_IDENTITY_TOOL,
            "--subject",
            "hook activity",
        ],
    );
    // The shell hook supplies its envelope UUID as --session-id while the
    // launcher export remains inherited. Neither presence needs a PID stamp.
    let entered = enter_identity_command(
        &workspace,
        ENTER_LAUNCHER_SESSION,
        None,
        &[
            "enter",
            "--tool",
            ENTER_IDENTITY_TOOL,
            "--session-id",
            ENTER_HOOK_SESSION,
        ],
    );
    assert_no_enter_collision(&workspace, &entered);
    // A foreign terminal has its own export/argument pair. The accepted hook
    // alias must not hide it, including on a later re-entry of the first agent.
    for (exported, explicit) in [
        ("other-terminal", "other-terminal"),
        (ENTER_LAUNCHER_SESSION, ENTER_HOOK_SESSION),
    ] {
        let entered = enter_identity_command(
            &workspace,
            exported,
            None,
            &[
                "enter",
                "--tool",
                ENTER_IDENTITY_TOOL,
                "--session-id",
                explicit,
            ],
        );
        assert_eq!(
            entered["data"]["enter"]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|warning| warning["code"] == "squad-id-active")
                .count(),
            1
        );
    }
    let risks = enter_identity_risks(&workspace);
    assert_eq!(risks.len(), 1);
    assert_eq!(
        risks[0]["from_session_id"],
        "sess:parent:other-terminal#live"
    );
    drop(daemon);
}

#[test]
fn enter_identity_new_alias_uses_caller_observer_evidence() {
    let workspace = Workspace::new("enter-identity-new-alias");
    let daemon = maybe_start_daemon(&workspace.cwd, &workspace.home);
    enter_identity(&workspace, ENTER_LAUNCHER_SESSION, Some("4242"));
    let entered = enter_identity(&workspace, ENTER_HOOK_SESSION, Some("4242"));
    assert_no_enter_collision(&workspace, &entered);
    drop(daemon);
}

#[test]
fn enter_identity_distinct_sessions_warn_once_with_caller_session() {
    let workspace = Workspace::new("enter-identity-second-terminal");
    let daemon = maybe_start_daemon(&workspace.cwd, &workspace.home);
    enter_identity(&workspace, ENTER_LAUNCHER_SESSION, Some("4242"));
    for _ in 0..2 {
        let entered = enter_identity(&workspace, "another-terminal", Some("4343"));
        assert_eq!(
            entered["data"]["enter"]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|w| w["code"] == "squad-id-active")
                .count(),
            1
        );
    }
    let risks = enter_identity_risks(&workspace);
    assert_eq!(risks.len(), 1, "re-enter must retain durable deduplication");
    assert_eq!(
        risks[0]["from_session_id"],
        "sess:parent:another-terminal#live"
    );
    drop(daemon);
}

#[test]
fn enter_identity_unproven_alias_still_warns() {
    let workspace = Workspace::new("enter-identity-unproven-alias");
    let daemon = maybe_start_daemon(&workspace.cwd, &workspace.home);
    enter_identity(&workspace, ENTER_LAUNCHER_SESSION, None);
    let entered = enter_identity(&workspace, ENTER_HOOK_SESSION, None);
    assert_eq!(
        entered["data"]["enter"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["code"] == "squad-id-active")
            .count(),
        1
    );
    assert_eq!(enter_identity_risks(&workspace).len(), 1);
    drop(daemon);
}

// R12: shared-branch / worktree hazard detector integration tests
// ---------------------------------------------------------------------------

/// R12a: a second tool entering a canonical checkout that is on a non-main
/// branch while the first tool is active receives a `shared-branch-hazard`
/// warning and a durable risk fact is written to the room.
///
/// Setup:
///   - Tool-A enters first (establishes presence, no hazard — solo).
///   - The checkout's HEAD is set to a non-main branch.
///   - Tool-B enters: now there is one active peer (tool-A), canonical clone,
///     non-main branch — hazard must fire for tool-B.
///
/// Verification: `rally room --json` surfaces a `current_risks` entry whose
/// subject contains "shared-branch-hazard".
#[test]
fn r12a_shared_branch_hazard_fires_for_second_tool_on_non_main_branch() {
    let workspace = Workspace::new("r12a-shared-branch-hazard");

    // Simulate a non-main branch by writing the HEAD file.
    fs::write(
        workspace.cwd.join(".git").join("HEAD"),
        "ref: refs/heads/feat/dangerous-shared-branch\n",
    )
    .unwrap();

    // Tool-A enters first: canonical clone, non-main branch, BUT no peers yet
    // (active_peer_count == 0) — hazard must NOT fire for tool-A.
    let enter_a = workspace.json(&["enter", "--tool", "tool-a:01", "--json"]);
    assert_eq!(enter_a["ok"], true, "tool-a enter must succeed");
    let warnings_a = enter_a["data"]["enter"]["warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let has_hazard_a = warnings_a
        .iter()
        .any(|w| w["code"].as_str() == Some("shared-branch-hazard"));
    assert!(
        !has_hazard_a,
        "solo tool-A must NOT produce shared-branch-hazard warning; got: {:?}",
        warnings_a
    );

    // Tool-B enters: tool-A is active -> active_peer_count == 1 -> hazard fires.
    let enter_b = workspace.json(&["enter", "--tool", "tool-b:01", "--json"]);
    assert_eq!(
        enter_b["ok"], true,
        "tool-b enter must succeed (warn, not block)"
    );
    let warnings_b = enter_b["data"]["enter"]["warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let has_hazard_b = warnings_b
        .iter()
        .any(|w| w["code"].as_str() == Some("shared-branch-hazard"));
    assert!(
        has_hazard_b,
        "tool-B must get shared-branch-hazard warning; got warnings: {:?}",
        warnings_b
    );

    // Verify a durable risk fact was recorded (not just a transient warning).
    let room = workspace.json(&["room", "--json"]);
    let risks = room["data"]["room"]["current_risks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let hazard_risk = risks.iter().find(|r| {
        r["subject"]
            .as_str()
            .map(|s| s.contains("shared-branch-hazard"))
            .unwrap_or(false)
    });
    assert!(
        hazard_risk.is_some(),
        "a durable shared-branch-hazard risk fact must appear in current_risks; got: {:?}",
        risks.iter().map(|r| &r["subject"]).collect::<Vec<_>>()
    );
    let risk = hazard_risk.unwrap();
    assert_eq!(
        risk["severity"].as_str(),
        Some("warn"),
        "shared-branch-hazard risk must have severity=warn"
    );
}

/// R12b: entering the same canonical checkout when HEAD is on `main` must NOT
/// produce a shared-branch-hazard warning or risk fact, even with an active peer.
#[test]
fn r12b_no_hazard_on_main_branch() {
    let workspace = Workspace::new("r12b-no-hazard-main");

    // Explicitly set HEAD to main.
    fs::write(
        workspace.cwd.join(".git").join("HEAD"),
        "ref: refs/heads/main\n",
    )
    .unwrap();

    // Tool-A enters first.
    let enter_a = workspace.json(&["enter", "--tool", "tool-a:01", "--json"]);
    assert_eq!(enter_a["ok"], true);

    // Tool-B enters with a peer active -- branch is main -> no hazard.
    let enter_b = workspace.json(&["enter", "--tool", "tool-b:01", "--json"]);
    assert_eq!(enter_b["ok"], true, "enter must succeed");
    let warnings_b = enter_b["data"]["enter"]["warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let has_hazard = warnings_b
        .iter()
        .any(|w| w["code"].as_str() == Some("shared-branch-hazard"));
    assert!(
        !has_hazard,
        "must NOT produce shared-branch-hazard when on main; warnings: {:?}",
        warnings_b
    );

    // Verify no risk fact recorded.
    let room = workspace.json(&["room", "--json"]);
    let risks = room["data"]["room"]["current_risks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let hazard_risk = risks.iter().any(|r| {
        r["subject"]
            .as_str()
            .map(|s| s.contains("shared-branch-hazard"))
            .unwrap_or(false)
    });
    assert!(
        !hazard_risk,
        "no shared-branch-hazard risk fact must appear when on main"
    );
}

// C-FLEET / Plan F adoption integration tests.

/// C-FLEET: `rally enter --tool <managed-style>` against a room with no
/// active managed-session for that tool surfaces the `unmanaged-agent`
/// warning and appends a durable risk fact visible via `rally room --json`.
#[test]
fn rally_enter_emits_unmanaged_agent_for_presence_only_tool() {
    let workspace = Workspace::new("rally-fleet-unmanaged");
    let enter = workspace.json(&["enter", "--tool", "claude_code:99", "--json"]);
    let warnings = enter["data"]["enter"]["warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let has_unmanaged = warnings
        .iter()
        .any(|w| w["code"] == "unmanaged-agent" && w["message"].as_str().is_some());
    assert!(
        has_unmanaged,
        "expected unmanaged-agent warning; got warnings: {warnings:?}"
    );

    let room = workspace.json(&["room", "--json"]);
    // DI-1: unmanaged-agent telemetry projects into `system_health`, not
    // `current_risks` (which now shows only human coordination risks).
    let risks = room["data"]["room"]["system_health"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let unmanaged_count = risks
        .iter()
        .filter(|r| {
            r["subject"]
                .as_str()
                .map(|s| s.starts_with("unmanaged-agent: claude_code:99"))
                .unwrap_or(false)
        })
        .count();
    assert_eq!(
        unmanaged_count, 1,
        "expected exactly one unmanaged-agent risk fact; risks: {risks:?}"
    );
}

/// A daemon-backed enter must not fetch the full durable ledger to decide
/// whether a managed tool is unmanaged. The complete command path stays
/// correct and repeatable even when canonical history exceeds one wire frame.
#[test]
fn routed_enter_keeps_managed_identity_over_eight_mib_ledger() {
    let workspace = Workspace::new("rally-enter-managed-wire-flood");
    let rally_dir = workspace.cwd.join(".rally");
    let engagement = "enter-managed-wire-flood";
    fs::create_dir_all(rally_dir.join("log")).unwrap();
    fs::write(
        rally_dir.join("active-engagement"),
        format!("{engagement}\n"),
    )
    .unwrap();
    let segment_path = rally_dir.join("log").join(format!("{engagement}.jsonl"));
    let mut segment = fs::File::create(&segment_path).unwrap();
    let now = "2026-09-04T00:00:00Z";
    let managed = [
        ("worker-01", "managed-worker-01", "rally-worker-01"),
        ("worker-02", "managed-worker-02", "rally-worker-02"),
    ];
    for (index, (tool, session_id, target)) in managed.iter().enumerate() {
        let seq = index as i64 + 1;
        let payload = json!({
            "schema": "agent-rally.fact.v1",
            "event_id": format!("managed-session-{seq}"),
            "seq": seq,
            "thread_id": format!("managed-session-thread-{seq}"),
            "kind": "session",
            "tool": tool,
            "role": null,
            "subject": format!("managed session {tool} active"),
            "scope": [],
            "created_at": now,
            "summary": "active codex session via tmux",
            "evidence": [],
            "target": tool,
            "ref": null,
            "status": "active",
            "severity": null,
            "uri": null,
            "from_session_id": null,
            "session": {
                "session_id": session_id,
                "name": tool,
                "agent": "codex",
                "tool": tool,
                "backend": "tmux",
                "cwd": workspace.cwd,
                "target": target
            }
        });
        writeln!(
            segment,
            "{}",
            json!({
                "seq": seq,
                "occurred_at": now,
                "event_type": "session",
                "payload": payload,
                "engagement": engagement
            })
        )
        .unwrap();
    }
    let padding = "x".repeat(16 * 1024);
    for seq in 3..=522i64 {
        let payload = json!({
            "schema": "agent-rally.fact.v1",
            "event_id": format!("enter-ledger-padding-{seq}"),
            "seq": seq,
            "thread_id": "enter-ledger-padding-thread",
            "kind": "lesson",
            "tool": "fixture",
            "role": null,
            "subject": format!("ledger padding {seq}"),
            "scope": [],
            "created_at": now,
            "summary": padding,
            "evidence": [],
            "target": null,
            "ref": null,
            "status": null,
            "severity": null,
            "uri": null,
            "from_session_id": null,
            "session": null
        });
        writeln!(
            segment,
            "{}",
            json!({
                "seq": seq,
                "occurred_at": now,
                "event_type": "lesson",
                "payload": payload,
                "engagement": engagement
            })
        )
        .unwrap();
    }
    segment.sync_all().unwrap();
    assert!(
        fs::metadata(&segment_path).unwrap().len() > 8 * 1024 * 1024,
        "fixture must exceed the daemon wire limit"
    );

    let daemon = start_daemon(&workspace.cwd, &workspace.home);
    for tool in ["worker-01", "worker-02", "worker-01"] {
        // The 8 MiB replay can exceed the 3s default watchdog on a loaded CI
        // runner (the watchdog itself advises `--timeout-ms` for large rooms).
        // This test verifies identity classification, not the default budget.
        let entered = workspace.json(&["enter", "--tool", tool, "--timeout-ms", "20000", "--json"]);
        let warnings = entered["data"]["enter"]["warnings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            warnings
                .iter()
                .all(|warning| warning["code"] != "unmanaged-agent"),
            "managed {tool} was falsely classified as unmanaged: {warnings:?}"
        );
    }
    let false_unmanaged_count = canonical_fact_rows(&workspace.cwd)
        .into_iter()
        .filter(|row| {
            row["payload"]["kind"] == "risk"
                && row["payload"]["subject"]
                    .as_str()
                    .is_some_and(|subject| subject.starts_with("unmanaged-agent: worker-"))
        })
        .count();
    assert_eq!(
        false_unmanaged_count, 0,
        "repeat enters must not persist false unmanaged telemetry"
    );

    // Exercise the emitted-telemetry path through the same oversized routed
    // command boundary. Each tool remains visibly unmanaged on every enter,
    // but its exact durable risk subject must be appended only once.
    for tool in ["worker-03", "worker-04", "worker-03"] {
        // The 8 MiB replay can exceed the 3s default watchdog on a loaded CI
        // runner (the watchdog itself advises `--timeout-ms` for large rooms).
        // This test verifies identity classification, not the default budget.
        let entered = workspace.json(&["enter", "--tool", tool, "--timeout-ms", "20000", "--json"]);
        let warnings = entered["data"]["enter"]["warnings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            warnings
                .iter()
                .filter(|warning| warning["code"] == "unmanaged-agent")
                .count(),
            1,
            "unmanaged {tool} must remain visible without duplicating its fact: {warnings:?}"
        );
    }
    let facts = canonical_fact_rows(&workspace.cwd);
    for tool in ["worker-03", "worker-04"] {
        let subject = format!("unmanaged-agent: {tool}");
        let exact_count = facts
            .iter()
            .filter(|row| {
                row["payload"]["kind"] == "risk"
                    && row["payload"]["tool"] == tool
                    && row["payload"]["subject"] == subject
            })
            .count();
        assert_eq!(
            exact_count, 1,
            "routed A/B/A enter must append exactly one risk for {tool}"
        );
    }

    drop(daemon);
}

/// C-FLEET: a tool that later runs `rally adopt` flips out of the
/// unmanaged-agent state. Under Plan F, adoption is limited to tmux/cmux
/// targets because Herdr is no longer a managed backend.
#[test]
fn rally_adopt_flips_stray_to_managed_with_cmux() {
    let workspace = Workspace::new("rally-fleet-adopt-cmux");

    let first_enter = workspace.json(&["enter", "--tool", "claude_code:42", "--json"]);
    let first_warnings = first_enter["data"]["enter"]["warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        first_warnings
            .iter()
            .any(|w| w["code"] == "unmanaged-agent"),
        "first enter must warn"
    );

    let adopt = workspace.json(&[
        "adopt",
        "stray-cmux",
        "--cmux",
        "workspace:42",
        "--tool",
        "claude_code:42",
        "--agent",
        "claude",
        "--json",
    ]);
    assert_eq!(adopt["schema"], "agent-rally.command.adopt.v1");
    assert_matches_schema("agent-rally.command.adopt.v1.json", &adopt);
    assert_eq!(adopt["data"]["adopt"]["session"]["target"], "workspace:42");
    assert_eq!(adopt["data"]["adopt"]["session"]["backend"], "cmux");
    assert_eq!(
        adopt["data"]["adopt"]["session"]["tool"], "claude_code:42",
        "explicit --tool must round-trip"
    );

    let second_enter = workspace.json(&["enter", "--tool", "claude_code:42", "--json"]);
    let second_warnings = second_enter["data"]["enter"]["warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let still_unmanaged = second_warnings
        .iter()
        .any(|w| w["code"] == "unmanaged-agent");
    assert!(
        !still_unmanaged,
        "after adopt, unmanaged-agent warning must not fire; warnings: {second_warnings:?}"
    );

    let sessions = workspace.json(&["sessions", "--json"]);
    let targets: Vec<String> = sessions["data"]["sessions"]["sessions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|s| s["target"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(
        targets.iter().any(|target| target == "workspace:42"),
        "adopted workspace:42 must show in sessions; got: {targets:?}"
    );
    let adopted_session = sessions["data"]["sessions"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["target"] == "workspace:42")
        .expect("adopted session row");
    assert_eq!(adopted_session["injectable"], true);
    assert_eq!(adopted_session["inject_via"], "cmux");

    let room = workspace.json(&["room", "--json"]);
    let row = room["data"]["agent_injectability"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["tool"] == "claude_code:42")
        .expect("claude_code:42 injectability row");
    assert_eq!(row["injectable"], true);
    assert_eq!(row["via"], "cmux");
    assert_eq!(row["target"], "workspace:42");
}

/// C-FLEET: `rally adopt` with neither --tmux nor --cmux is a clear usage
/// error, not a silent success.
#[test]
fn rally_adopt_requires_tmux_or_cmux() {
    let workspace = Workspace::new("rally-fleet-adopt-noargs");
    let output = workspace.output(&["adopt", "foo", "--json"]);
    assert!(!output.status.success(), "expected non-zero exit");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let value: Value =
        serde_json::from_str(stderr.trim()).expect("stderr must be JSON on usage error");
    let msg = value["error"].as_str().unwrap_or("");
    assert!(
        msg.contains("--tmux") && msg.contains("--cmux"),
        "expected --tmux/--cmux usage error; got: {msg}"
    );
}

/// Duplicate adoption must be rejected by target, even if a later caller uses
/// a different `--tool` value.
#[test]
fn rally_adopt_rejects_duplicate_target_across_different_tools() {
    let workspace = Workspace::new("rally-adopt-target-dedup");

    let first = workspace.json(&[
        "adopt",
        "first-adoptee",
        "--json",
        "--tmux",
        "rally-shared",
        "--tool",
        "claude_code:adopt-a",
        "--backend",
        "tmux",
    ]);
    assert_eq!(first["data"]["adopt"]["session"]["target"], "rally-shared");

    let second = workspace.output(&[
        "adopt",
        "second-adoptee",
        "--json",
        "--tmux",
        "rally-shared",
        "--tool",
        "claude_code:adopt-b",
        "--backend",
        "tmux",
    ]);
    assert!(
        !second.status.success(),
        "duplicate-target adopt with different tool succeeded; stdout: {}",
        String::from_utf8_lossy(&second.stdout)
    );
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains("already adopted") || stderr.contains("rally-shared"),
        "expected dedup error mentioning target; got stderr: {stderr}"
    );
}

// ===========================================================================
// Phase 1b: per-agent linked worktree provisioning.
// ===========================================================================

/// Default behavior: `rally run` with no special flag and no env override
/// provisions a dedicated linked git worktree on a per-agent branch.
#[test]
fn rally_run_default_provisions_per_agent_worktree() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace("rally-run-default-worktree");

    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "reviewer",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert_eq!(run["schema"], "agent-rally.command.run.v1");
    assert_matches_schema("agent-rally.command.run.v1.json", &run);

    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .expect("session_id");
    let branch = run["data"]["run"]["session"]["branch"]
        .as_str()
        .expect("branch must be populated under default isolation");
    let worktree_path = run["data"]["run"]["session"]["worktree_path"]
        .as_str()
        .expect("worktree_path must be populated under default isolation");
    let cwd = run["data"]["run"]["session"]["cwd"].as_str().expect("cwd");

    assert_eq!(branch, format!("rally/{session_id}"));
    assert_ne!(branch, "main", "agent branch must not be main");

    let wt = PathBuf::from(worktree_path);
    assert!(
        wt.exists(),
        "worktree path {} must exist on disk after rally run",
        wt.display()
    );
    let expected_wt = workspace
        .cwd
        .join(".rally")
        .join("worktrees")
        .join(session_id);
    assert_eq!(
        wt.canonicalize().unwrap_or(wt.clone()),
        expected_wt
            .canonicalize()
            .unwrap_or_else(|_| expected_wt.clone()),
        "worktree must live under .rally/worktrees/<session-id>/"
    );

    assert_eq!(cwd, worktree_path);

    let head = Command::new("git")
        .arg("-C")
        .arg(&wt)
        .args(["symbolic-ref", "--short", "HEAD"])
        .output()
        .unwrap();
    assert!(head.status.success());
    assert_eq!(
        String::from_utf8_lossy(&head.stdout).trim(),
        branch,
        "the worktree's HEAD must be the per-agent branch"
    );

    let start = run["data"]["run"]["commands"]["start"][0]
        .as_array()
        .unwrap();
    let joined = start
        .iter()
        .map(|v| v.as_str().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        joined.contains(worktree_path),
        "backend start command must cd into the worktree; got: {joined}"
    );
}

/// Two agents launched in the same repo get two distinct linked worktrees on
/// two distinct branches, but both resolve to the same `.rally/` room.
#[test]
fn two_rally_runs_get_distinct_worktrees_sharing_one_room() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace("rally-run-two-worktrees");

    let first = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "alpha",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    let second = workspace.json(&[
        "run",
        "codex",
        "--json",
        "--name",
        "beta",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);

    let wt_a = first["data"]["run"]["session"]["worktree_path"]
        .as_str()
        .unwrap();
    let wt_b = second["data"]["run"]["session"]["worktree_path"]
        .as_str()
        .unwrap();
    let br_a = first["data"]["run"]["session"]["branch"].as_str().unwrap();
    let br_b = second["data"]["run"]["session"]["branch"].as_str().unwrap();
    assert_ne!(wt_a, wt_b, "the two worktrees must be distinct paths");
    assert_ne!(br_a, br_b, "the two agents must be on distinct branches");
    assert!(PathBuf::from(wt_a).exists());
    assert!(PathBuf::from(wt_b).exists());

    let canonical_room = workspace.cwd.join(".rally").join("facts.db");
    assert!(
        canonical_room.exists(),
        "canonical room must exist at {}",
        canonical_room.display()
    );
    assert!(
        !PathBuf::from(wt_a).join(".rally").join("facts.db").exists(),
        "linked worktree A must not carry its own facts.db"
    );
    assert!(
        !PathBuf::from(wt_b).join(".rally").join("facts.db").exists(),
        "linked worktree B must not carry its own facts.db"
    );

    let mut room_from_wt = Command::new(env!("CARGO_BIN_EXE_rally"));
    room_from_wt
        .current_dir(wt_a)
        .env("HOME", &workspace.home)
        .args(["sessions", "--json"]);
    let out = room_from_wt.output().unwrap();
    assert!(
        out.status.success(),
        "sessions from inside linked worktree must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    let sessions = value["data"]["sessions"]["sessions"].as_array().unwrap();
    assert_eq!(
        sessions.len(),
        2,
        "sessions from one linked worktree must see both agents"
    );
}

/// `rally stop` removes the per-agent worktree and, when safe, its branch.
#[test]
fn rally_stop_removes_per_agent_worktree() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace("rally-run-stop-removes-wt");
    let tmux_stub = workspace.observable_tmux_stub();

    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "stoppable",
        "--backend",
        "tmux",
        "--tmux-bin",
        &tmux_stub,
    ]);
    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let worktree_path = run["data"]["run"]["session"]["worktree_path"]
        .as_str()
        .unwrap()
        .to_string();
    let branch = run["data"]["run"]["session"]["branch"]
        .as_str()
        .unwrap()
        .to_string();

    assert!(PathBuf::from(&worktree_path).exists());

    let stop = workspace.json(&["stop", &session_id, "--json", "--tmux-bin", &tmux_stub]);
    assert_eq!(stop["schema"], "agent-rally.command.session-action.v1");

    assert!(
        !PathBuf::from(&worktree_path).exists(),
        "worktree path {worktree_path} must be removed by rally stop"
    );

    let wl = Command::new("git")
        .arg("-C")
        .arg(&workspace.cwd)
        .args(["worktree", "list"])
        .output()
        .unwrap();
    assert!(wl.status.success());
    let listing = String::from_utf8_lossy(&wl.stdout);
    assert!(
        !listing.contains(&worktree_path),
        "git worktree list must not mention removed worktree; got: {listing}"
    );

    let branch_check = Command::new("git")
        .arg("-C")
        .arg(&workspace.cwd)
        .args(["rev-parse", "--verify", "--quiet", &branch])
        .output()
        .unwrap();
    assert!(
        !branch_check.status.success(),
        "empty per-agent branch {branch} must be deleted after stop"
    );
}

#[test]
fn rally_stop_retains_registration_and_worktree_when_death_is_unconfirmed() {
    if !git_available() {
        return;
    }
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace("rally-stop-death-unconfirmed");
    let tmux_stub = workspace.observable_tmux_stub();
    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "stuck",
        "--backend",
        "tmux",
        "--tmux-bin",
        &tmux_stub,
    ]);
    let session = &run["data"]["run"]["session"];
    let session_id = session["session_id"].as_str().unwrap();
    let worktree_path = PathBuf::from(session["worktree_path"].as_str().unwrap());
    fs::write(
        &tmux_stub,
        format!(
            "#!/bin/sh\ncase \"$1\" in\n display-message) printf '%s\\t%s\\t%s\\t%s\\t%s\\t%s\\t%s\\t%s\\n' '%1' '101' '202' '/tmp/rally-test.sock' '0' '0' '0' '0' ;;\n list-panes) echo '%1 rally-{session_id}' ;;\nesac\nexit 0\n"
        ),
    )
    .unwrap();
    let output = workspace.output(&["stop", session_id, "--json", "--tmux-bin", &tmux_stub]);
    assert!(
        !output.status.success(),
        "stdout: {} stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("backend death unconfirmed"));
    assert!(worktree_path.exists());
    let sessions = workspace.json(&["sessions", "--json", "--tmux-bin", &tmux_stub]);
    assert!(
        sessions["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["session_id"] == session_id)
    );
}

#[test]
fn rally_stop_closes_failed_binding_without_stopping_or_removing_worktree() {
    if !git_available() {
        return;
    }
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace("rally-stop-unverified-retains-wt");
    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "unbound",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    let session = &run["data"]["run"]["session"];
    assert!(session["tmux_binding_error"].is_string());
    let path = PathBuf::from(session["worktree_path"].as_str().unwrap());
    let stop = workspace.json(&[
        "stop",
        session["session_id"].as_str().unwrap(),
        "--json",
        "--tmux-bin",
        "/usr/bin/false",
    ]);
    assert_eq!(stop["data"]["stop"]["commands"], json!([]));
    assert!(
        stop["data"]["stop"]["output"]
            .as_str()
            .unwrap()
            .contains("backend was not stopped")
    );
    assert!(
        path.exists(),
        "unverified process may still be using its worktree"
    );
    assert_eq!(
        workspace.json(&["sessions", "--json", "--tmux-bin", "/usr/bin/true"])["data"]["sessions"]
            ["sessions"],
        json!([])
    );
}

/// `rally run --shared` and `--no-worktree` opt out of worktree isolation.
#[test]
fn rally_run_shared_flag_opts_out_of_worktree() {
    let _run_guard = serialize_rally_run();
    let mut workspace = Workspace::new("rally-run-shared-flag");
    workspace.suppress_worktree = false;

    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--shared",
        "--name",
        "shared-mode",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert_eq!(run["schema"], "agent-rally.command.run.v1");
    assert!(
        run["data"]["run"]["session"]["worktree_path"].is_null(),
        "--shared must skip worktree provisioning"
    );
    assert!(
        run["data"]["run"]["session"]["branch"].is_null(),
        "--shared must skip branch creation"
    );
    let cwd = run["data"]["run"]["session"]["cwd"].as_str().unwrap();
    let cwd_path = PathBuf::from(cwd);
    assert_eq!(
        cwd_path.canonicalize().unwrap_or(cwd_path),
        workspace
            .cwd
            .canonicalize()
            .unwrap_or_else(|_| workspace.cwd.clone()),
        "--shared session's cwd must be the canonical checkout"
    );

    let run_alt = workspace.json(&[
        "run",
        "codex",
        "--json",
        "--no-worktree",
        "--name",
        "alt-mode",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert!(
        run_alt["data"]["run"]["session"]["worktree_path"].is_null(),
        "--no-worktree must also skip worktree provisioning"
    );
}

/// `rally run --dry-run` reports the planned worktree path and branch without
/// touching the filesystem.
#[test]
fn rally_run_dry_run_reports_planned_worktree_without_touching_disk() {
    let _run_guard = serialize_rally_run();
    let mut workspace = Workspace::new("rally-run-dryrun-plan");
    workspace.suppress_worktree = false;

    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--dry-run",
        "--name",
        "planner",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert_eq!(run["data"]["run"]["mode"], "dry-run");
    let planned_wt = run["data"]["run"]["session"]["worktree_path"]
        .as_str()
        .expect("dry-run must still advertise planned worktree path");
    let planned_branch = run["data"]["run"]["session"]["branch"]
        .as_str()
        .expect("dry-run must still advertise planned branch");
    assert!(
        planned_wt.contains(".rally/worktrees/"),
        "planned worktree path must point under .rally/worktrees/; got {planned_wt}"
    );
    assert!(
        planned_branch.starts_with("rally/"),
        "planned branch must use rally/ prefix; got {planned_branch}"
    );
    assert!(
        !PathBuf::from(planned_wt).exists(),
        "dry-run must not create the worktree on disk"
    );
}

/// Bounded Codex work is launched through Rally's lifecycle worker, carries
/// the registered identity, and never exposes its prompt in the command plan.
#[test]
fn rally_run_codex_task_renders_one_shot_command_and_lifecycle() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-run-codex-task");
    let prompt = "inspect graph latency; do not mutate state";

    let run = workspace.json(&[
        "run",
        "codex",
        "--json",
        "--dry-run",
        "--shared",
        "--name",
        "graph-worker",
        "--tool",
        "codex:graph-worker",
        "--task",
        prompt,
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);

    assert_eq!(run["data"]["run"]["session"]["task_scoped"], true);
    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap();
    let start = run["data"]["run"]["commands"]["start"][0]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        start.contains(&format!("RALLY_SESSION_ID={session_id}")),
        "{start}"
    );
    assert!(
        start.contains("RALLY_TOOL_ID=codex:graph-worker"),
        "{start}"
    );
    assert!(start.contains("RALLY_MANAGED_SESSION_MODE=task"), "{start}");
    assert!(start.contains("task-worker --session-id"), "{start}");
    assert!(
        !start.contains(prompt),
        "task prompt leaked in argv: {start}"
    );

    let persistent = workspace.json(&[
        "run",
        "codex",
        "--json",
        "--dry-run",
        "--shared",
        "--name",
        "persistent-worker",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert!(persistent["data"]["run"]["session"]["task_scoped"].is_null());
    let persistent_start = persistent["data"]["run"]["commands"]["start"][0]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        persistent_start.contains("RALLY_MANAGED_SESSION_MODE=persistent"),
        "{persistent_start}"
    );
    assert!(
        !persistent_start.contains("codex exec"),
        "{persistent_start}"
    );
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "requires debug-only mock agent or prelaunch failure"
)]
fn rally_run_codex_task_exits_captures_result_and_cleans_lifecycle() {
    if !git_available() || !tmux_available() {
        return;
    }
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace("rally-run-codex-task-lifecycle");
    let fake_codex = workspace.cwd.join("fake-codex.sh");
    let prompt_capture = workspace.cwd.join("captured-prompt.txt");
    let argv_capture = workspace.cwd.join("captured-argv.txt");
    write_executable(
        &fake_codex,
        r#"#!/bin/sh
result=""
printf '%s\n' "$*" > "$RALLY_TEST_ARGV_CAPTURE"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output-last-message|-o)
      result="$2"
      shift 2
      ;;
    --)
      shift
      break
      ;;
    *)
      shift
      ;;
  esac
done
prompt=$(cat)
printf '%s' "$prompt" > "$RALLY_TEST_PROMPT_CAPTURE"
printf 'completed: %s\n' "$prompt" > "$result"
"#,
    );

    let prompt = "-review resume exact prompt";
    let output = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_DAEMON_AUTOSTART", "0")
        .env("RALLY_TASK_AGENT_BIN", &fake_codex)
        .env("RALLY_TEST_PROMPT_CAPTURE", &prompt_capture)
        .env("RALLY_TEST_ARGV_CAPTURE", &argv_capture)
        .args([
            "run",
            "codex",
            "--json",
            "--name",
            "bounded-lifecycle",
            "--task",
            prompt,
            "--backend",
            "tmux",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr={} stdout={}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let run: Value = serde_json::from_slice(&output.stdout).unwrap();
    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap();
    let task_id = run["data"]["run"]["session"]["task_id"].as_str().unwrap();
    let target = run["data"]["run"]["session"]["target"].as_str().unwrap();
    let worktree = PathBuf::from(
        run["data"]["run"]["session"]["worktree_path"]
            .as_str()
            .unwrap(),
    );
    let command_plan = run["data"]["run"]["commands"].to_string();
    assert!(
        !command_plan.contains(prompt),
        "prompt leaked: {command_plan}"
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        let live = Command::new("tmux")
            .args(["has-session", "-t", target])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !live {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !Command::new("tmux")
            .args(["has-session", "-t", target])
            .status()
            .map(|status| status.success())
            .unwrap_or(false),
        "task tmux session stayed live"
    );

    assert_eq!(fs::read_to_string(&prompt_capture).unwrap(), prompt);
    let child_argv = fs::read_to_string(&argv_capture).unwrap();
    assert!(
        child_argv.contains("exec --output-last-message"),
        "{child_argv}"
    );
    assert!(child_argv.ends_with("-- -\n"), "{child_argv}");
    assert!(!child_argv.contains(prompt), "prompt leaked in child argv");

    let sessions = workspace.json(&["sessions", "--json"]);
    assert!(
        sessions["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|session| session["session"]["session_id"] != session_id)
    );
    assert!(!worktree.exists(), "task worktree was not removed");

    let result_path = workspace
        .cwd
        .join(".rally/task-results")
        .join(format!("{task_id}.md"));
    assert_eq!(
        fs::read_to_string(&result_path).unwrap(),
        format!("completed: {prompt}\n")
    );
    assert_eq!(
        fs::metadata(&result_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        !workspace
            .cwd
            .join(".rally/task-input")
            .join(format!("{session_id}.prompt"))
            .exists()
    );

    let artifacts = workspace.json(&["artifacts", "--json"]);
    assert!(
        artifacts
            .to_string()
            .contains(result_path.to_string_lossy().as_ref())
    );

    // Reusing the same session name for a prompt equal to a Codex subcommand
    // still treats it as stdin task text and preserves a distinct result.
    let second_prompt = "review";
    let second_output = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_DAEMON_AUTOSTART", "0")
        .env("RALLY_TASK_AGENT_BIN", &fake_codex)
        .env("RALLY_TEST_PROMPT_CAPTURE", &prompt_capture)
        .env("RALLY_TEST_ARGV_CAPTURE", &argv_capture)
        .args([
            "run",
            "codex",
            "--json",
            "--shared",
            "--name",
            "bounded-lifecycle",
            "--task",
            second_prompt,
            "--backend",
            "tmux",
        ])
        .output()
        .unwrap();
    assert!(second_output.status.success());
    let second: Value = serde_json::from_slice(&second_output.stdout).unwrap();
    let second_task_id = second["data"]["run"]["session"]["task_id"]
        .as_str()
        .unwrap();
    let second_target = second["data"]["run"]["session"]["target"].as_str().unwrap();
    assert_ne!(second_task_id, task_id);
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline
        && Command::new("tmux")
            .args(["has-session", "-t", second_target])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    {
        thread::sleep(Duration::from_millis(50));
    }
    let second_result = workspace
        .cwd
        .join(".rally/task-results")
        .join(format!("{second_task_id}.md"));
    assert_eq!(
        fs::read_to_string(&second_result).unwrap(),
        "completed: review\n"
    );
    assert_eq!(
        fs::read_to_string(&result_path).unwrap(),
        format!("completed: {prompt}\n")
    );
    assert_eq!(fs::read_to_string(&prompt_capture).unwrap(), second_prompt);
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "requires debug-only mock agent or prelaunch failure"
)]
fn routed_codex_task_finalizes_over_eight_mib_ledger() {
    if !git_available() || !tmux_available() {
        return;
    }
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace("rally-run-codex-task-large-routed");
    let fake_codex = workspace.cwd.join("fake-codex-large-routed.sh");
    write_executable(
        &fake_codex,
        r#"#!/bin/sh
result=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output-last-message|-o)
      result="$2"
      shift 2
      ;;
    --)
      shift
      break
      ;;
    *)
      shift
      ;;
  esac
done
prompt=$(cat)
printf 'completed: %s\n' "$prompt" > "$result"
"#,
    );

    // Initialize canonical room metadata, then enlarge the append-only segment
    // before rallyd takes ownership. The task worker must still resolve its
    // exact active session through a bounded daemon reply during finalization.
    workspace.json(&["enter", "--tool", "fixture", "--json"]);
    let segment_path = fs::read_dir(workspace.cwd.join(".rally/log"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
        .expect("room initialization must create one active segment");
    let engagement = segment_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap()
        .to_string();
    let mut segment = fs::OpenOptions::new()
        .append(true)
        .open(&segment_path)
        .unwrap();
    let start_seq = canonical_fact_rows(&workspace.cwd)
        .iter()
        .filter_map(|row| row["seq"].as_i64())
        .max()
        .unwrap_or(0)
        + 1;
    let padding = "x".repeat(16 * 1024);
    for seq in start_seq..start_seq + 520 {
        let payload = json!({
            "schema": "agent-rally.fact.v1",
            "event_id": format!("task-finalize-padding-{seq}"),
            "seq": seq,
            "thread_id": "task-finalize-padding-thread",
            "kind": "lesson",
            "tool": "fixture",
            "role": null,
            "subject": format!("task finalize ledger padding {seq}"),
            "scope": [],
            "created_at": "2026-09-04T00:00:00Z",
            "summary": padding,
            "evidence": [],
            "target": null,
            "ref": null,
            "status": null,
            "severity": null,
            "uri": null,
            "from_session_id": null,
            "session": null
        });
        writeln!(
            segment,
            "{}",
            json!({
                "seq": seq,
                "occurred_at": "2026-09-04T00:00:00Z",
                "event_type": "lesson",
                "payload": payload,
                "engagement": engagement
            })
        )
        .unwrap();
    }
    segment.sync_all().unwrap();
    assert!(
        fs::metadata(&segment_path).unwrap().len() > 8 * 1024 * 1024,
        "fixture must exceed the daemon wire limit"
    );

    let daemon = start_daemon(&workspace.cwd, &workspace.home);
    let prompt = "finalize across a bounded daemon query";
    let output = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_DAEMON_AUTOSTART", "0")
        .env("RALLY_TASK_AGENT_BIN", &fake_codex)
        .args([
            "run",
            "codex",
            "--json",
            "--name",
            "bounded-large-routed",
            "--task",
            prompt,
            "--backend",
            "tmux",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr={} stdout={}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let run: Value = serde_json::from_slice(&output.stdout).unwrap();
    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let task_id = run["data"]["run"]["session"]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let target = run["data"]["run"]["session"]["target"]
        .as_str()
        .unwrap()
        .to_string();
    let worktree = PathBuf::from(
        run["data"]["run"]["session"]["worktree_path"]
            .as_str()
            .unwrap(),
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline
        && Command::new("tmux")
            .args(["has-session", "-t", &target])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(!worktree.exists(), "task worktree was not removed");

    let rows = canonical_fact_rows(&workspace.cwd);
    let latest_session = rows
        .iter()
        .filter(|row| {
            row["payload"]["kind"] == "session"
                && row["payload"]["session"]["session_id"] == session_id
        })
        .max_by_key(|row| row["seq"].as_i64().unwrap_or_default())
        .expect("task session facts must remain queryable canonically");
    assert_eq!(latest_session["payload"]["status"], "stopped");
    assert!(rows.iter().any(|row| {
        row["payload"]["kind"] == "artifact"
            && row["payload"]["from_session_id"] == session_id
            && row["payload"]["status"] == "complete"
    }));
    let result_path = workspace
        .cwd
        .join(".rally/task-results")
        .join(format!("{task_id}.md"));
    assert_eq!(
        fs::read_to_string(result_path).unwrap(),
        format!("completed: {prompt}\n")
    );

    drop(daemon);
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "requires debug-only mock agent or prelaunch failure"
)]
fn rally_run_codex_task_completion_preserves_same_tool_sibling_claim() {
    if !git_available() || !tmux_available() {
        return;
    }
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace("rally-run-codex-task-sibling-claim");
    let fake_codex = workspace.cwd.join("fake-codex-wait.sh");
    write_executable(
        &fake_codex,
        r#"#!/bin/sh
result=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output-last-message|-o)
      result="$2"
      shift 2
      ;;
    --)
      shift
      break
      ;;
    *)
      shift
      ;;
  esac
done
release_file=$(cat)
while [ ! -e "$release_file" ]; do
  sleep 0.05
done
printf 'completed after release\n' > "$result"
"#,
    );

    let release_a = workspace.cwd.join("release-a");
    let release_b = workspace.cwd.join("release-b");
    let launch = |name: &str, release: &Path| {
        let output = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&workspace.cwd)
            .env("HOME", &workspace.home)
            .env("RALLY_DAEMON_AUTOSTART", "0")
            .env("RALLY_TASK_AGENT_BIN", &fake_codex)
            .args([
                "run",
                "codex",
                "--json",
                "--shared",
                "--name",
                name,
                "--tool",
                "codex:shared-task",
                "--task",
                release.to_str().unwrap(),
                "--backend",
                "tmux",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "launch failed: stderr={} stdout={}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let run_a = launch("claim-owner-a", &release_a);
    let run_b = launch("claim-owner-b", &release_b);
    let session_a = run_a["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap();
    let session_b = run_b["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap();
    let target_a = run_a["data"]["run"]["session"]["target"].as_str().unwrap();
    let target_b = run_b["data"]["run"]["session"]["target"].as_str().unwrap();

    let claim_a = workspace.json_with_session_mode(
        session_a,
        Some("task"),
        &[
            "say",
            "claim",
            "--json",
            "--tool",
            "codex:shared-task",
            "--subject",
            "task A claim",
            "--path",
            "src/task-a.rs",
        ],
    );
    let claim_b = workspace.json_with_session_mode(
        session_b,
        Some("task"),
        &[
            "say",
            "claim",
            "--json",
            "--tool",
            "codex:shared-task",
            "--subject",
            "task B claim",
            "--path",
            "src/task-b.rs",
        ],
    );
    assert_eq!(
        claim_a["data"]["say"]["fact"]["from_session_id"],
        format!("sess:managed:{session_a}#live")
    );
    assert_eq!(
        claim_b["data"]["say"]["fact"]["from_session_id"],
        format!("sess:managed:{session_b}#live")
    );
    let claim_a_id = claim_a["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    let claim_b_id = claim_b["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    fs::write(&release_a, "release\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline
        && Command::new("tmux")
            .args(["has-session", "-t", target_a])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !Command::new("tmux")
            .args(["has-session", "-t", target_a])
            .status()
            .map(|status| status.success())
            .unwrap_or(false),
        "completed task A remained live"
    );
    let room = workspace.json(&["room", "--json"]);
    let active_claims = room["data"]["room"]["active_claims"].as_array().unwrap();
    assert!(
        active_claims
            .iter()
            .all(|claim| claim["event_id"] != claim_a_id),
        "completed task retained its own claim: {room:#}"
    );
    assert!(
        active_claims
            .iter()
            .any(|claim| claim["event_id"] == claim_b_id),
        "task completion released the same-tool sibling claim: {room:#}"
    );
    let release_facts = canonical_fact_rows(&workspace.cwd)
        .into_iter()
        .filter(|row| row["payload"]["kind"] == "release" && row["payload"]["ref"] == claim_a_id)
        .collect::<Vec<_>>();
    assert_eq!(release_facts.len(), 1, "expected one exact release fact");
    assert_eq!(
        release_facts[0]["payload"]["from_session_id"],
        format!("sess:managed:{session_a}#live"),
        "release fact must use the claimant's normalized managed lease"
    );

    fs::write(&release_b, "release\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline
        && Command::new("tmux")
            .args(["has-session", "-t", target_b])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !Command::new("tmux")
            .args(["has-session", "-t", target_b])
            .status()
            .map(|status| status.success())
            .unwrap_or(false),
        "completed task B remained live"
    );
}

#[test]
fn rally_inject_rejects_task_scoped_session() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-inject-task-scoped");
    let run = workspace.json(&[
        "run",
        "codex",
        "--json",
        "--shared",
        "--name",
        "one-shot",
        "--task",
        "bounded work",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap();

    let output = workspace.output(&[
        "inject",
        session_id,
        "--text",
        "second prompt",
        "--json",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert!(!output.status.success());
    let body = String::from_utf8_lossy(if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    });
    assert!(body.contains("task-scoped"), "{body}");
    assert!(body.contains("prompt was fixed at launch"), "{body}");
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "requires debug-only mock agent or prelaunch failure"
)]
fn rally_run_codex_task_retains_and_reports_dirty_worktree() {
    if !git_available() || !tmux_available() {
        return;
    }
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace("rally-run-codex-task-dirty-worktree");
    let fake_codex = workspace.cwd.join("fake-codex-dirty.sh");
    write_executable(
        &fake_codex,
        r#"#!/bin/sh
result=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --output-last-message|-o)
      result="$2"
      shift 2
      ;;
    --)
      shift
      break
      ;;
    *)
      shift
      ;;
  esac
done
prompt=$(cat)
printf 'uncommitted: %s\n' "$prompt" > agent-output.txt
printf 'completed: %s\n' "$prompt" > "$result"
"#,
    );

    let output = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_DAEMON_AUTOSTART", "0")
        .env("RALLY_TASK_AGENT_BIN", &fake_codex)
        .args([
            "run",
            "codex",
            "--json",
            "--name",
            "dirty-task",
            "--task",
            "produce a local draft",
            "--backend",
            "tmux",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr={} stdout={}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let run: Value = serde_json::from_slice(&output.stdout).unwrap();
    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap();
    let target = run["data"]["run"]["session"]["target"].as_str().unwrap();
    let worktree = PathBuf::from(
        run["data"]["run"]["session"]["worktree_path"]
            .as_str()
            .unwrap(),
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline
        && Command::new("tmux")
            .args(["has-session", "-t", target])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(worktree.exists(), "dirty worktree must remain recoverable");
    assert_eq!(
        fs::read_to_string(worktree.join("agent-output.txt")).unwrap(),
        "uncommitted: produce a local draft\n"
    );
    let sessions = workspace.json(&["sessions", "--json"]);
    assert!(
        sessions["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|session| session["session"]["session_id"] != session_id)
    );
    let artifacts = workspace.json(&["artifacts", "--json"]);
    let artifact_text = artifacts.to_string();
    assert!(
        artifact_text.contains("worktree_retained:"),
        "{artifact_text}"
    );
    assert!(
        artifact_text.contains(worktree.to_string_lossy().as_ref()),
        "{artifact_text}"
    );
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "requires debug-only mock agent or prelaunch failure"
)]
fn rally_run_codex_task_reaps_child_when_stdin_write_fails() {
    if !git_available() || !tmux_available() {
        return;
    }
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace("rally-run-codex-task-broken-stdin");
    let fake_codex = workspace.cwd.join("fake-codex-broken-stdin.py");
    let pid_capture = workspace.cwd.join("child-pid.txt");
    write_executable(
        &fake_codex,
        r#"#!/usr/bin/python3
import os
import time

with open(os.environ["RALLY_TEST_CHILD_PID_CAPTURE"], "w", encoding="utf-8") as handle:
    handle.write(str(os.getpid()))
os.close(0)
time.sleep(30)
"#,
    );
    // Exceed a typical pipe buffer so the child closing stdin forces EPIPE
    // even if the writer begins before the Python process reaches os.close().
    let prompt = "x".repeat(96 * 1024);
    let output = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_DAEMON_AUTOSTART", "0")
        .env("RALLY_TASK_AGENT_BIN", &fake_codex)
        .env("RALLY_TEST_CHILD_PID_CAPTURE", &pid_capture)
        .args([
            "run",
            "codex",
            "--json",
            "--name",
            "broken-stdin",
            "--task",
            &prompt,
            "--backend",
            "tmux",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let run: Value = serde_json::from_slice(&output.stdout).unwrap();
    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap();
    let target = run["data"]["run"]["session"]["target"].as_str().unwrap();

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline
        && (!pid_capture.exists()
            || Command::new("tmux")
                .args(["has-session", "-t", target])
                .status()
                .map(|status| status.success())
                .unwrap_or(false))
    {
        thread::sleep(Duration::from_millis(50));
    }
    let child_pid = fs::read_to_string(&pid_capture)
        .expect("fake child must publish its pid before closing")
        .trim()
        .to_string();
    assert!(
        !Command::new("kill")
            .args(["-0", &child_pid])
            .status()
            .map(|status| status.success())
            .unwrap_or(false),
        "stdin failure left child pid {child_pid} alive"
    );
    let sessions = workspace.json(&["sessions", "--json"]);
    assert!(
        sessions["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|session| session["session"]["session_id"] != session_id)
    );
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "requires debug-only mock agent or prelaunch failure"
)]
fn rally_run_codex_task_unlink_failure_never_starts_child() {
    if !git_available() || !tmux_available() {
        return;
    }
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace("rally-run-codex-task-unlink-failure");
    let fake_codex = workspace.cwd.join("fake-codex-must-not-start.sh");
    let started_capture = workspace.cwd.join("child-started.txt");
    write_executable(
        &fake_codex,
        r#"#!/bin/sh
printf 'started\n' > "$RALLY_TEST_PROMPT_CAPTURE"
cat >/dev/null
"#,
    );
    let output = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_DAEMON_AUTOSTART", "0")
        .env("RALLY_TASK_AGENT_BIN", &fake_codex)
        .env("RALLY_TEST_PROMPT_CAPTURE", &started_capture)
        .env("RALLY_TEST_TASK_INPUT_UNLINK_FAILURE", "1")
        .args([
            "run",
            "codex",
            "--json",
            "--name",
            "unlink-failure",
            "--task",
            "must remain private",
            "--backend",
            "tmux",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let run: Value = serde_json::from_slice(&output.stdout).unwrap();
    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap();
    let target = run["data"]["run"]["session"]["target"].as_str().unwrap();
    let prompt_path = workspace
        .cwd
        .join(".rally/task-input")
        .join(format!("{session_id}.prompt"));

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline
        && Command::new("tmux")
            .args(["has-session", "-t", target])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !started_capture.exists(),
        "child started despite unlink failure"
    );
    assert!(
        prompt_path.exists(),
        "failed unlink must leave an explicit stale-session recovery path"
    );

    let reap = workspace.json(&["sessions", "--reap", "--json"]);
    assert!(
        reap["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|session| session["session"]["session_id"] != session_id)
    );
    assert!(
        !prompt_path.exists(),
        "stale-session reap must remove input"
    );
}

#[test]
fn native_model_plans_are_private_and_side_effect_free() {
    let _run_guard = serialize_rally_run();
    let mut ws = Workspace::new("native-model-plan");
    ws.suppress_worktree = false;
    for (host, model) in [
        ("claude-code", "opus"),
        ("codex", "provider/gpt-5.4"),
        ("agy", "gemini-4-neon-high"),
        ("ollama", "qwen3.8:27b"),
    ] {
        for backend in ["tmux", "cmux", "ptyd", "ptyd-strict"] {
            for task in [false, true] {
                let mut args = vec![
                    "run",
                    host,
                    "--model",
                    model,
                    "--backend",
                    backend,
                    "--dry-run",
                    "--json",
                    "--tool",
                    "agent:observer",
                ];
                if task {
                    args.extend(["--task", "private\n'$(exit 5)'"]);
                }
                let body = ws.json(&args);
                let run = &body["data"]["run"];
                let session = &run["session"];
                assert_eq!(session["model"]["requested"], model);
                assert_eq!(session["model"]["status"], "unverified");
                assert_eq!(session["model"]["observed"], Value::Null);
                assert_eq!(session["tool"], "agent:observer");
                assert!(!body.to_string().contains("private\\n'"));
                let start = run["commands"]["start"].to_string();
                assert!(
                    start.contains(if task { "task-worker" } else { model }),
                    "{start}"
                );
                assert!(!ws.cwd.join(".rally").exists());
            }
        }
    }
}

/// Reserve two sessions in one room and start the delayed workers in reverse.
/// The fake transport never runs a real model or requires a tmux server.
#[test]
#[cfg(debug_assertions)]
fn native_model_workers_keep_their_own_request_and_fail_closed() {
    let _run_guard = serialize_rally_run();
    let ws = Workspace::new("native-model-workers");
    let fake = ws.cwd.join("provider");
    write_executable(
        &fake,
        r#"#!/bin/sh
set -eu
model=
while [ "$#" -gt 0 ]; do
    if [ "$1" = --model ]; then model=$2; shift; fi
    shift
done
test "$(cat)" = 'sensitive task' || exit 8
echo 'sensitive diagnostics' >&2
case "$model" in
  opus) model=claude-sonnet-4-6 ;;
  error) echo "Please sign in" >&2; exit 17 ;;
esac
printf '{"type":"result","subtype":"success","is_error":false,"modelUsage":{"%s":{}},"result":"answer-%s"}\n' "$model" "$model"
"#,
    );
    let mut runs = Vec::new();
    for model in ["first", "second", "opus", "error", "stale"] {
        let out = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&ws.cwd)
            .env("HOME", &ws.home)
            .env("RALLY_TASK_AGENT_BIN", &fake)
            .env("RALLY_DAEMON_AUTOSTART", "0")
            .args([
                "run",
                "claude",
                "--model",
                model,
                "--task",
                "sensitive task",
                "--json",
                "--shared",
                "--backend",
                "tmux",
                "--tmux-bin",
                "/usr/bin/true",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        let session = &body["data"]["run"]["session"];
        let sid = session["session_id"].as_str().unwrap().to_owned();
        let tid = session["task_id"].as_str().unwrap().to_owned();
        runs.push((model, sid, tid));
    }
    for (model, sid, tid) in runs.into_iter().rev() {
        let result = ws.cwd.join(format!(".rally/task-results/{tid}.md"));
        if model == "stale" {
            fs::write(&result, "old response").unwrap();
        }
        let out = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&ws.cwd)
            .env("HOME", &ws.home)
            .env("RALLY_TASK_AGENT_BIN", &fake)
            .env("RALLY_DAEMON_AUTOSTART", "0")
            .env("RALLY_SESSION_ID", &sid)
            .args(["task-worker", "--session-id", &sid])
            .output()
            .unwrap();
        let success = matches!(model, "first" | "second");
        assert_eq!(
            out.status.code(),
            Some(match model {
                "error" => 17,
                "opus" | "stale" => 1,
                _ => 0,
            }),
            "{out:?}"
        );
        assert!(!String::from_utf8_lossy(&out.stderr).contains("sensitive"));
        assert!(
            !ws.cwd
                .join(format!(".rally/task-input/{sid}.prompt"))
                .exists()
        );
        let rows = canonical_fact_rows(&ws.cwd);
        assert!(!serde_json::to_string(&rows).unwrap().contains("sensitive"));
        let fact = &rows
            .iter()
            .find(|r| r["payload"]["thread_id"] == format!("task-result-{tid}"))
            .unwrap()["payload"];
        assert_eq!(fact["status"], if success { "complete" } else { "failed" });
        assert_eq!(fact["uri"].is_string(), success);
        assert_eq!(result.exists(), success);
        let stopped = &rows
            .iter()
            .find(|r| {
                r["payload"]["session"]["task_id"] == tid && r["payload"]["status"] == "stopped"
            })
            .unwrap()["payload"]["session"];
        assert_eq!(stopped["model"]["requested"], model);
        if success {
            assert_eq!(
                fs::read_to_string(&result).unwrap(),
                format!("answer-{model}")
            );
            assert_eq!(stopped["model"]["observed"], model);
            assert_eq!(
                fs::metadata(&result).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        if model == "error" {
            assert!(fact["evidence"].to_string().contains("failure:auth"));
            assert!(
                fact["evidence"]
                    .to_string()
                    .contains("process_exit_code:17")
            );
        }
        if model == "opus" {
            assert_eq!(stopped["model"]["status"], "mismatch");
            assert_eq!(stopped["model"]["observed"], "claude-sonnet-4-6");
            assert!(
                fact["evidence"]
                    .to_string()
                    .contains("model_status:mismatch")
            );
        }
    }
}

#[test]
fn native_model_missing_provider_and_remote_ollama_leave_no_room() {
    let ws = Workspace::new("native-model-unavailable");
    for (host, word) in [("claude", "PATH"), ("ollama", "OLLAMA_HOST")] {
        let out = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&ws.cwd)
            .env("HOME", &ws.home)
            .env("PATH", "/usr/bin:/bin")
            .env("OLLAMA_HOST", "https://example.invalid")
            .env("RALLY_DAEMON_AUTOSTART", "0")
            .args([
                "run",
                host,
                "--model",
                "example",
                "--backend",
                "tmux",
                "--tmux-bin",
                "/usr/bin/true",
            ])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(word),
            "{out:?}"
        );
        assert!(!ws.cwd.join(".rally").exists());
    }
}

#[test]
fn native_model_rejections_precede_reservation() {
    let mut ws = Workspace::new("native-model-reject");
    ws.suppress_worktree = false;
    for args in [
        vec!["claude", "--model", ""],
        vec!["agy", "--model=-flag"],
        vec!["codex", "--model", "bad\nvalue"],
        vec!["codex", "--model", "$(id)"],
        vec!["gemini", "--model", "other"],
        vec!["opencode", "--model", "other"],
        vec!["ollama"],
        vec!["ollama", "--model", "name:cloud"],
        vec!["ollama", "--model", "gpt-oss:20b-cloud"],
        vec!["claude", "--model", "opus", "--command-json", r#"["echo"]"#],
        vec!["custom", "--model", "x", "--command-json", r#"["echo"]"#],
        vec![
            "codex",
            "--task",
            "secret-task",
            "--command-json",
            r#"["echo"]"#,
        ],
    ] {
        let mut cmd = vec![
            "run",
            "--json",
            "--backend",
            "tmux",
            "--tmux-bin",
            "/usr/bin/true",
        ];
        cmd.extend(&args);
        let out = ws.output(&cmd);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("secret-task"));
        assert!(!ws.cwd.join(".rally").exists(), "{args:?}");
    }
}

#[test]
fn rally_run_task_rejects_unsupported_agent_before_session_reservation() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-run-unsupported-task");
    let output = workspace.output(&[
        "run",
        "gemini",
        "--task",
        "bounded work",
        "--json",
        "--shared",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert!(!output.status.success());
    let body = String::from_utf8_lossy(if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    });
    assert!(
        body.contains("--task is not supported for gemini"),
        "{body}"
    );

    if workspace.cwd.join(".rally").exists() {
        let sessions = workspace.json(&["sessions", "--json"]);
        assert!(
            sessions["data"]["sessions"]["sessions"]
                .as_array()
                .unwrap()
                .is_empty(),
            "unsupported task mode must not reserve a managed session"
        );
    }
}

// =============================================================================
// Pull-based obligation inbox (`rally inbox`)
// =============================================================================

/// Backdate every ledger fact by `age_secs` and drop the derived caches so the
/// next read reprojects from the segments.
///
/// `DirectRoomStore::facts` reconciles segments into `facts.db` by event id and
/// skips ids it already holds, so editing a segment line in place does NOT change
/// what a read returns until the derived files are removed. That removal is the
/// product's own recovery path.
fn backdate_all_facts(cwd: &Path, age_secs: i64) {
    let stamp = {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let secs = now.as_secs() as i64 - age_secs;
        rally_time::Timestamp::from_unix_timestamp(secs)
            .unwrap()
            .utc_seconds()
    };
    let log_dir = cwd.join(".rally/log");
    for entry in fs::read_dir(&log_dir).unwrap().filter_map(Result::ok) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        let mut rewritten = String::with_capacity(text.len());
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let mut row: Value = match serde_json::from_str(line) {
                Ok(row) => row,
                Err(_) => {
                    rewritten.push_str(line);
                    rewritten.push('\n');
                    continue;
                }
            };
            row["payload"]["created_at"] = Value::String(stamp.clone());
            rewritten.push_str(&serde_json::to_string(&row).unwrap());
            rewritten.push('\n');
        }
        fs::write(&path, rewritten).unwrap();
    }
    let rally = cwd.join(".rally");
    for name in [
        "facts.db",
        "facts.db-wal",
        "facts.db-shm",
        ".reconcile-cache.json",
        "snapshot.cache.json",
    ] {
        fs::remove_file(rally.join(name)).ok();
    }
}

fn inbox_ids(workspace: &Workspace, tool: &str) -> Vec<String> {
    let value = workspace.json(&["inbox", "--tool", tool, "--json"]);
    assert_matches_schema("agent-rally.command.inbox.v1.json", &value);
    value["data"]["inbox"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["event_id"].as_str().unwrap().to_string())
        .collect()
}

/// goal.md C1 + C2 + C3, end to end through the real CLI.
///
/// One handoff addressed to `codex`, aged 30 days — the same age at which
/// `reaper::DEFAULT_HANDOFF_EXPIRY_SECS` expires a handoff — with the room
/// entered twice so the read cursor is past it. Neither age nor cursor may empty
/// the inbox, and only a receiver-authored ack may.
#[test]
fn rally_inbox_survives_age_and_cursor_and_clears_only_on_receiver_ack() {
    let workspace = Workspace::new("rally-inbox-age-cursor-ack");

    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "claude_code:01",
        "--target",
        "codex",
        "--subject",
        "please review the transport demotion",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Enter twice: `command_enter` sets the cursor to `snapshot.max_seq`, so
    // after the second enter the obligation is well behind the read position.
    workspace.json(&["enter", "--tool", "codex", "--json"]);
    workspace.json(&["enter", "--tool", "codex", "--json"]);

    // 30 days old, matching goal.md's C2 falsifier.
    backdate_all_facts(&workspace.cwd, 30 * 24 * 60 * 60);

    assert_eq!(
        inbox_ids(&workspace, "codex"),
        vec![handoff_id.clone()],
        "neither 30 days of age nor two cursor advances may empty the inbox"
    );

    // `enter` must still SURFACE it, with the reason that distinguishes a
    // persistent unanswered obligation from a fresh item.
    let entered = workspace.json(&["enter", "--tool", "codex", "--json"]);
    let attention = entered["data"]["enter"]["attention"].as_array().unwrap();
    assert!(
        attention.iter().any(|item| {
            item["event_id"].as_str() == Some(handoff_id.as_str())
                && item["reason"].as_str() == Some("open_obligation")
        }),
        "enter must re-surface an unanswered obligation past the cursor: {attention:?}"
    );

    // A SENDER-authored artifact referencing it does not clear the receiver's
    // obligation (goal.md C3's falsifier).
    workspace.json(&[
        "say",
        "artifact",
        "--json",
        "--tool",
        "claude_code:01",
        "--subject",
        "sender commentary",
        "--ref",
        &handoff_id,
        "--evidence",
        "still waiting",
    ]);
    assert_eq!(
        inbox_ids(&workspace, "codex"),
        vec![handoff_id.clone()],
        "only the receiver can answer for the receiver"
    );

    // The receiver's own receipt clears exactly that item.
    workspace.json(&[
        "say",
        "receipt",
        "--json",
        "--tool",
        "codex",
        "--subject",
        "acked",
        "--ref",
        &handoff_id,
    ]);
    assert!(
        inbox_ids(&workspace, "codex").is_empty(),
        "a receiver-authored receipt empties the inbox"
    );
}

/// `rally inbox` is READ-ONLY: it writes no fact and advances no cursor. If it
/// did either, the act of looking would change what is surfaced next — which is
/// the erasure class this whole feature removes.
#[test]
fn rally_inbox_is_read_only() {
    let workspace = Workspace::new("rally-inbox-read-only");

    workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "claude_code:01",
        "--target",
        "codex",
        "--subject",
        "read-only check",
    ]);
    let before = workspace.json(&["room", "--json"])["data"]["room"]["max_seq"]
        .as_i64()
        .unwrap();

    for _ in 0..3 {
        workspace.json(&["inbox", "--tool", "codex", "--json"]);
    }

    let after = workspace.json(&["room", "--json"])["data"]["room"]["max_seq"]
        .as_i64()
        .unwrap();
    assert_eq!(before, after, "rally inbox must append no fact");
}

#[test]
fn receiver_can_resolve_an_obligation_after_reaper_expires_the_handoff() {
    let workspace = Workspace::new("rally-inbox-reaper-resolve");
    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "claude_code:01",
        "--target",
        "codex",
        "--subject",
        "survive liveness cleanup",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap()
        .to_string();
    backdate_all_facts(&workspace.cwd, 31 * 24 * 60 * 60);
    workspace.json(&["doctor", "--reap-stale", "--apply", "--json"]);

    let room = workspace.json(&["room", "--json"]);
    assert!(
        room["data"]["room"]["open_handoffs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|fact| fact["event_id"] != handoff_id),
        "reaper must close the liveness handoff"
    );
    assert_eq!(inbox_ids(&workspace, "codex"), vec![handoff_id.clone()]);

    let wrong = workspace.output(&[
        "say",
        "resolve",
        "--json",
        "--tool",
        "claude_code:01",
        "--subject",
        "sender cannot answer for receiver",
        "--ref",
        &handoff_id,
    ]);
    assert!(!wrong.status.success());
    assert_eq!(inbox_ids(&workspace, "codex"), vec![handoff_id.clone()]);

    workspace.json(&[
        "say",
        "resolve",
        "--json",
        "--tool",
        "codex",
        "--subject",
        "receiver resolved expired handoff",
        "--ref",
        &handoff_id,
    ]);
    assert!(inbox_ids(&workspace, "codex").is_empty());
}

/// `next.inbox` rides along on the `next` result, so the coordination hook can
/// render the count without spawning a second `rally` process per fire.
#[test]
fn rally_next_embeds_the_inbox_without_a_second_command() {
    let workspace = Workspace::new("rally-next-embeds-inbox");

    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "claude_code:01",
        "--target",
        "codex",
        "--subject",
        "embedded inbox check",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap()
        .to_string();

    let next = workspace.json(&["next", "--tool", "codex", "--json"]);
    assert_matches_schema("agent-rally.command.next.v1.json", &next);
    let inbox = &next["data"]["next"]["inbox"];
    assert_eq!(inbox["count"].as_u64(), Some(1));
    assert_eq!(inbox["handoffs"].as_u64(), Some(1));
    assert_eq!(inbox["artifacts"].as_u64(), Some(0));
    assert_eq!(
        inbox["items"][0]["event_id"].as_str(),
        Some(handoff_id.as_str())
    );
    assert!(
        inbox["items"][0]["ack_command"]
            .as_str()
            .unwrap()
            .contains("--ref"),
        "each item carries the command that clears it"
    );
}

/// The `Ignore` half of [`next::StaleTargetedPolicy`], end to end.
///
/// `command_self_exit_check` must still reach a non-actionable cycle with an
/// ancient targeted handoff present. Without the policy split, `rally next`'s new
/// age-independence would make `next_actionable` permanently true and a session
/// holding one unanswered handoff could never self-exit — a real regression, not
/// a hypothetical.
#[test]
fn self_exit_check_still_reaches_an_empty_cycle_with_an_ancient_handoff() {
    let workspace = Workspace::new("self-exit-ancient-handoff");

    let handoff = workspace.json(&[
        "say",
        "handoff",
        "--json",
        "--tool",
        "claude_code:01",
        "--target",
        "codex",
        "--subject",
        "ancient unanswered work",
    ]);
    let handoff_id = handoff["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap()
        .to_string();

    backdate_all_facts(&workspace.cwd, 30 * 24 * 60 * 60);

    // The obligation is still owed — it has not been erased, only de-prioritised
    // for the self-exit question.
    assert_eq!(inbox_ids(&workspace, "codex"), vec![handoff_id.clone()]);

    let check = workspace.json(&["self-exit-check", "--tool", "codex", "--json"]);
    assert_eq!(
        check["data"]["self_exit_check"]["next_actionable"].as_bool(),
        Some(false),
        "an ancient handoff must not pin next_actionable true for self-exit"
    );
    assert_eq!(
        check["data"]["self_exit_check"]["empty_cycle"].as_bool(),
        Some(true),
        "the session must still be able to reach an empty cycle"
    );

    // And `rally next` — the other caller — DOES still surface it.
    let next = workspace.json(&["next", "--tool", "codex", "--json"]);
    assert_eq!(
        next["data"]["next"]["action"].as_str(),
        Some("respond_to_handoff"),
        "rally next surfaces the same handoff self-exit ignores"
    );
    assert_eq!(
        next["data"]["next"]["target_event_id"].as_str(),
        Some(handoff_id.as_str())
    );
}

#[test]
fn stop_tombstones_a_stale_managed_session() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-stop-stale-session");
    let fake_tmux = workspace.cwd.join("fake-tmux-stop-stale.sh");
    write_executable(
        &fake_tmux,
        r#"#!/bin/sh
case "$1" in
  new-session) exit 0 ;;
  list-panes) echo "no server running on /tmp/rally-test" >&2; exit 1 ;;
  kill-session) echo "can't find session: $3" >&2; exit 1 ;;
  *) exit 0 ;;
esac
"#,
    );
    let fake_tmux = fake_tmux.to_string_lossy().to_string();
    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "gone",
        "--backend",
        "tmux",
        "--tmux-bin",
        &fake_tmux,
    ]);
    let session_id = run["data"]["run"]["session"]["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let sessions = workspace.json(&["sessions", "--json", "--tmux-bin", &fake_tmux]);
    assert_eq!(
        sessions["data"]["sessions"]["sessions"][0]["liveness"],
        "stale"
    );

    // Regression: stop used to refuse a stale session with an error telling
    // the caller to run `rally stop` — the very command that failed.
    let stop = workspace.json(&["stop", &session_id, "--json", "--tmux-bin", &fake_tmux]);
    assert_eq!(stop["ok"], true, "{stop:#}");
    let after = workspace.json(&["sessions", "--json", "--tmux-bin", &fake_tmux]);
    assert_eq!(
        after["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "stop must tombstone a stale session: {after:#}"
    );
}

/// A tmux double whose pane `%1` runs `pane_pid`. The pane turns unverifiable while
/// `$0.copy-mode` exists and disappears with its server while `$0.gone` exists.
fn stateful_tmux(workspace: &Workspace, pane_pid: u32) -> String {
    let path = workspace.cwd.join("fake-tmux-stateful.sh");
    write_executable(
        &path,
        &format!(
            r#"#!/bin/sh
if [ -f "$0.gone" ]; then echo "no server running on /tmp/rally-test" >&2; exit 1; fi
mode=0; [ -f "$0.copy-mode" ] && mode=1
case "$1" in
  display-message) printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' '%1' '{pane_pid}' '202' '/tmp/rally-test.sock' '0' "$mode" '0' '0' ;;
  list-panes) echo 'rally-session @1 %1' ;;
  kill-session) touch "$0.gone" ;;
esac
exit 0
"#
        ),
    );
    path.to_string_lossy().into_owned()
}

/// Launch a managed lane on `tmux`; returns its session id and tool.
fn run_lane(workspace: &Workspace, tmux: &str, name: &str) -> (String, String) {
    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        name,
        "--backend",
        "tmux",
        "--tmux-bin",
        tmux,
    ]);
    let session = &run["data"]["run"]["session"];
    (
        session["session_id"].as_str().unwrap().to_string(),
        session["tool"].as_str().unwrap().to_string(),
    )
}

fn claim_for_lane(workspace: &Workspace, session_id: &str, tool: &str, scope: &[&str]) {
    let mut args = vec![
        "say",
        "claim",
        "--json",
        "--tool",
        tool,
        "--subject",
        "lane",
    ];
    args.extend_from_slice(scope);
    workspace.json_with_session_mode(session_id, Some("persistent"), &args);
}

fn claim_owners(workspace: &Workspace) -> Vec<String> {
    workspace.json(&["room", "--json"])["data"]["room"]["active_claims"]
        .as_array()
        .unwrap()
        .iter()
        .map(|claim| claim["tool"].as_str().unwrap().to_string())
        .collect()
}

/// A pane in copy mode cannot be verified, so nothing is stopped: the worker is
/// still running and must keep what it owns.
#[test]
fn stop_keeps_the_claims_of_a_worker_it_did_not_stop() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-stop-copy-mode");
    let tmux = stateful_tmux(&workspace, std::process::id());
    let (session_id, tool) = run_lane(&workspace, &tmux, "lane");
    claim_for_lane(&workspace, &session_id, &tool, &["--path", "src/lane.rs"]);

    fs::write(format!("{tmux}.copy-mode"), "").unwrap();
    let stop = workspace.json(&["stop", &session_id, "--json", "--tmux-bin", &tmux]);
    assert_eq!(claim_owners(&workspace), [tool]);
    let output = stop["data"]["stop"]["output"].as_str().unwrap();
    assert!(output.contains("backend was not stopped"), "{output}");
    assert!(output.contains("claims"), "says what it kept: {output}");

    let rival = workspace.output(&[
        "say",
        "claim",
        "--json",
        "--tool",
        "rival:01",
        "--path",
        "src/lane.rs",
        "--subject",
        "take over",
    ]);
    assert!(!rival.status.success(), "the file is still owned");
}

/// The tmux server no longer lists the pane, but its process still runs (for
/// example, the caller reached a different server).
#[test]
fn stop_keeps_claims_while_the_pane_process_is_alive() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-stop-live-pid");
    let tmux = stateful_tmux(&workspace, std::process::id());
    let (session_id, tool) = run_lane(&workspace, &tmux, "lane");
    claim_for_lane(&workspace, &session_id, &tool, &["--path", "src/lane.rs"]);
    fs::write(format!("{tmux}.gone"), "").unwrap();
    workspace.json(&["stop", &session_id, "--json", "--tmux-bin", &tmux]);
    assert_eq!(claim_owners(&workspace), [tool]);
}

/// The counterpart: a pane confirmed gone, process included, frees its claims.
#[test]
fn stop_releases_the_claims_of_a_worker_confirmed_gone() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-stop-confirmed-gone");
    let mut exited = Command::new("true").spawn().unwrap();
    exited.wait().unwrap();
    let tmux = stateful_tmux(&workspace, exited.id());
    let (session_id, tool) = run_lane(&workspace, &tmux, "lane");
    claim_for_lane(&workspace, &session_id, &tool, &["--path", "src/lane.rs"]);
    fs::write(format!("{tmux}.gone"), "").unwrap();
    workspace.json(&["stop", &session_id, "--json", "--tmux-bin", &tmux]);
    assert!(claim_owners(&workspace).is_empty());
}

/// `rally adopt` probes the default tmux, so put the double first in PATH.
fn adopt_lane(workspace: &Workspace, tmux: &str, target: &str) -> (String, String) {
    let bin = workspace.cwd.join("bin");
    fs::create_dir_all(&bin).unwrap();
    write_executable(
        &bin.join("tmux"),
        &format!("#!/bin/sh\nexec '{tmux}' \"$@\"\n"),
    );
    let output = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_DAEMON_AUTOSTART", "0")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .args(["adopt", "lane", "--tmux", target, "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    let session = &body["data"]["adopt"]["session"];
    (
        session["session_id"].as_str().unwrap().to_string(),
        session["tool"].as_str().unwrap().to_string(),
    )
}

/// The first worker was not confirmed gone when its registration closed. A new
/// session under the same name must not inherit its claims, neither those held
/// at that moment nor one the worker makes afterwards.
#[test]
fn stopping_a_new_session_keeps_the_claims_of_an_earlier_worker_with_its_name() {
    let _run_guard = serialize_rally_run();
    for claims_first in [true, false] {
        let workspace = Workspace::new("rally-stop-reused-name");
        let tmux = stateful_tmux(&workspace, std::process::id());
        let (first, tool) = run_lane(&workspace, &tmux, "lane");
        let claim = || claim_for_lane(&workspace, &first, &tool, &["--path", "src/lane.rs"]);
        if claims_first {
            claim();
        }
        let copy_mode = format!("{tmux}.copy-mode");
        fs::write(&copy_mode, "").unwrap();
        workspace.json(&["stop", &first, "--json", "--tmux-bin", &tmux]);
        fs::remove_file(&copy_mode).unwrap();

        let (second, _) = adopt_lane(&workspace, &tmux, "dev");
        if !claims_first {
            claim();
        }
        // This stop kills the replacement's tmux session.
        workspace.json(&["stop", &second, "--json", "--tmux-bin", &tmux]);
        assert_eq!(claim_owners(&workspace), [tool.as_str()], "{claims_first}");
        assert_ne!(first, second);
    }
}

/// Claims can outlive a registration without an unconfirmed stop, for example
/// after a reap. They still keep the name from being handed out, and an
/// explicit request for it is refused.
#[test]
fn a_session_id_with_active_claims_is_not_handed_out_again() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-session-held-id");
    let tmux = stateful_tmux(&workspace, std::process::id());
    let (first, tool) = run_lane(&workspace, &tmux, "lane");
    claim_for_lane(&workspace, &first, &tool, &["--path", "src/lane.rs"]);
    fs::write(format!("{tmux}.gone"), "").unwrap();
    let reaped = workspace.json(&["sessions", "--reap", "--json", "--tmux-bin", &tmux]);
    let left = reaped["data"]["sessions"]["sessions"].as_array().unwrap();
    assert_eq!(left.len(), 0, "{reaped:#}");
    assert_eq!(claim_owners(&workspace), [tool.as_str()]);
    fs::remove_file(format!("{tmux}.gone")).unwrap();

    let explicit = workspace.output(&[
        "run",
        "claude",
        "--json",
        "--name",
        "lane",
        "--session-id",
        &first,
        "--backend",
        "tmux",
        "--tmux-bin",
        &tmux,
    ]);
    assert!(!explicit.status.success(), "{explicit:?}");
    let (second, _) = run_lane(&workspace, &tmux, "lane");
    assert_ne!(first, second);
}

/// `session:window.pane` is a valid tmux target that no listing prints. Not
/// finding it there says nothing about the worker.
#[test]
fn stop_keeps_the_claims_behind_an_unbound_compound_target() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-stop-compound-target");
    let tmux = stateful_tmux(&workspace, std::process::id());
    fs::write(format!("{tmux}.copy-mode"), "").unwrap();
    let (session_id, tool) = adopt_lane(&workspace, &tmux, "rally-session:0.0");
    claim_for_lane(&workspace, &session_id, &tool, &["--path", "src/lane.rs"]);

    let reaped = workspace.json(&["sessions", "--reap", "--json", "--tmux-bin", &tmux]);
    let left = reaped["data"]["sessions"]["sessions"].as_array().unwrap();
    assert_eq!(left.len(), 1, "{reaped:#}");
    workspace.json(&["stop", &session_id, "--json", "--tmux-bin", &tmux]);
    assert_eq!(claim_owners(&workspace), [tool]);
}

/// Two lanes read one shared resource. Stopping the first must free its own
/// claims, the second of which overlaps the first, and leave the peer's alone.
#[test]
fn stop_releases_claims_that_share_a_read_resource_with_a_live_peer() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-stop-shared-read");
    let tmux = workspace.observable_tmux_stub();
    let (session_id, tool) = run_lane(&workspace, &tmux, "lane");
    let shared = "shared_read:file:common.rs";
    for path in ["src/lane.rs", "src/lane2.rs"] {
        let scope = ["--path", path, "--scope", shared];
        claim_for_lane(&workspace, &session_id, &tool, &scope);
    }
    let peer = ["--path", "src/peer.rs", "--scope", shared];
    claim_for_lane(&workspace, "peer-session", "peer:01", &peer);

    workspace.json(&["stop", &session_id, "--json", "--tmux-bin", &tmux]);
    assert_eq!(claim_owners(&workspace), ["peer:01"]);
}

/// Stopping a managed lane must release its claims even when a live peer works
/// in the same fan-out run.
#[test]
fn stop_releases_a_managed_claim_in_a_run_shared_with_a_live_peer() {
    let _run_guard = serialize_rally_run();
    let workspace = Workspace::new("rally-stop-shared-run");
    let fake_tmux = workspace.cwd.join("fake-tmux-stop-run.sh");
    write_executable(
        &fake_tmux,
        r#"#!/bin/sh
case "$1" in
  new-session) exit 0 ;;
  list-panes) echo "no server running on /tmp/rally-test" >&2; exit 1 ;;
  kill-session) echo "can't find session: $3" >&2; exit 1 ;;
  *) exit 0 ;;
esac
"#,
    );
    let fake_tmux = fake_tmux.to_string_lossy().to_string();
    let run = workspace.json(&[
        "run",
        "claude",
        "--json",
        "--name",
        "lane",
        "--backend",
        "tmux",
        "--tmux-bin",
        &fake_tmux,
    ]);
    let session = &run["data"]["run"]["session"];
    let session_id = session["session_id"].as_str().unwrap();
    let tool = session["tool"].as_str().unwrap();
    for (tool, lease, path) in [
        (tool, session_id, "src/lane.rs"),
        ("peer:01", "peer-session", "src/peer.rs"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&workspace.cwd)
            .env("HOME", &workspace.home)
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITHUB_RUN_ID")
            .env("RALLY_HOOKS", "off")
            .env("RALLY_SESSION_ID", lease)
            .envs((lease == session_id).then_some(("RALLY_MANAGED_SESSION_MODE", "persistent")))
            .args([
                "say",
                "claim",
                "--tool",
                tool,
                "--path",
                path,
                "--run",
                "RUN",
                "--subject",
                "lane",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    let stop = workspace.json(&["stop", session_id, "--json", "--tmux-bin", &fake_tmux]);
    assert_eq!(stop["ok"], true, "{stop:#}");
    let room = workspace.json(&["room", "--json"]);
    let owners: Vec<_> = room["data"]["room"]["active_claims"]
        .as_array()
        .unwrap()
        .iter()
        .map(|claim| claim["tool"].as_str().unwrap())
        .collect();
    assert_eq!(owners, ["peer:01"]);
    let recent = workspace.json(&["recent", "--kind", "release", "--json"]);
    let rows = recent["data"]["recent"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{recent:#}");
    assert!(
        !rows[0]["fact"].to_string().contains("run:RUN"),
        "nobody placed this release in the run: {recent:#}"
    );
}

/// A successful Git provision followed by a refused record append must never
/// start a backend, silently delete the checkout, or report an active agent.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "requires debug-only mock agent or prelaunch failure"
)]
fn run_prelaunch_record_failure_retires_reservation_and_preserves_worktree() {
    run_prelaunch_failure_case("record", true);
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "requires debug-only mock agent or prelaunch failure"
)]
fn run_prelaunch_record_failure_exposes_recovery_when_retirement_fails() {
    run_prelaunch_failure_case("retirement", false);
}

fn run_prelaunch_failure_case(failure: &str, retirement_succeeds: bool) {
    let _run_guard = serialize_rally_run();
    let workspace = real_repo_workspace(&format!("rally-run-prelaunch-{failure}"));
    let stub = workspace.home.join("tmux-prelaunch");
    fs::write(
        &stub,
        r#"#!/bin/sh
case "$1" in
  new-session) touch "$0.started"; exit 0 ;;
  kill-session) touch "$0.stopped" ;;
esac
echo 'no server running' >&2
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(&workspace.cwd)
        .env("HOME", &workspace.home)
        .env("RALLY_DAEMON_AUTOSTART", "0")
        .env("RALLY_HOOK_TIMEOUT_MS", "15000")
        .env_remove("RALLY_NO_WORKTREE")
        .env("RALLY_TEST_RUN_PRELAUNCH_RECORD_FAILURE", failure)
        .args([
            "run",
            "claude",
            "--name",
            "failed",
            "--backend",
            "tmux",
            "--tmux-bin",
            stub.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let reply: Value = serde_json::from_slice(&output.stdout).expect("structured failure");
    assert_eq!(reply["command"], "partial_commit", "{reply:#}");
    let recovery = &reply["data"]["launch_recovery"];
    assert_eq!(recovery["backend_started"], false, "{reply:#}");
    assert_eq!(
        recovery["reservation_state"],
        if retirement_succeeds {
            "stopped"
        } else {
            "retirement_unconfirmed"
        }
    );
    let retained = PathBuf::from(
        recovery["worktree_retained"]
            .as_str()
            .expect("retained path"),
    );
    assert!(
        retained.join(".git").is_file(),
        "provisioned worktree preserved"
    );
    let marker = PathBuf::from(format!("{}.started", stub.display()));
    assert!(
        !marker.exists(),
        "backend must not start before durable identity"
    );
    let session = recovery["session"]["session_id"].as_str().unwrap();
    let sessions = workspace.json(&["sessions", "--json", "--tmux-bin", stub.to_str().unwrap()]);
    let active = sessions["data"]["sessions"]["sessions"].as_array().unwrap();
    assert_eq!(
        active.len(),
        usize::from(!retirement_succeeds),
        "{sessions:#}"
    );
    if !retirement_succeeds {
        assert_eq!(
            recovery["stop_command"],
            format!("rally stop {session} --json")
        );
        workspace.json(&[
            "stop",
            session,
            "--json",
            "--tmux-bin",
            stub.to_str().unwrap(),
        ]);
        assert!(
            retained.exists(),
            "registration-only stop preserves unlaunched checkout"
        );
        assert!(!marker.exists());
        assert!(
            !PathBuf::from(format!("{}.stopped", stub.display())).exists(),
            "recovery must not send a backend stop"
        );
    }
    // A distinct name is a valid retry without overwriting the retained checkout.
    let retry = workspace.json(&[
        "run",
        "claude",
        "--name",
        "retry",
        "--backend",
        "tmux",
        "--tmux-bin",
        stub.to_str().unwrap(),
        "--json",
    ]);
    assert_ne!(retry["data"]["run"]["session"]["session_id"], session);
    assert!(marker.exists(), "only the valid retry reaches the backend");
    assert!(retained.exists());
}

#[test]
fn run_worktree_failure_in_commitless_repo_leaves_no_active_session() {
    let _run_guard = serialize_rally_run();
    let (cwd, cwd_guard) = temp_path("rally-run-no-commits-cwd");
    let (home, home_guard) = temp_path("rally-run-no-commits-home");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&home).unwrap();
    let init = Command::new("git")
        .arg("init")
        .arg("-q")
        .current_dir(&cwd)
        .status()
        .unwrap();
    assert!(init.success());
    let workspace = Workspace {
        cwd,
        home,
        global_index: false,
        suppress_worktree: false,
        _roots: vec![cwd_guard, home_guard],
    };
    let run = workspace.output(&[
        "run",
        "custom",
        "--command-json",
        r#"["true"]"#,
        "--json",
        "--backend",
        "tmux",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    assert!(
        !run.status.success(),
        "worktree add must fail with no commits"
    );
    let sessions = workspace.json(&["sessions", "--json", "--tmux-bin", "/usr/bin/true"]);
    assert_eq!(
        sessions["data"]["sessions"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "a run whose worktree provisioning failed must not leave an active session: {sessions:#}"
    );
}
