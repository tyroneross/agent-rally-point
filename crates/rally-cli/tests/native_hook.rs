// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Ten golden tests for `rally hook before-write`, per
//! The native before-write contract's C2 table with
//! the binding plan-critic revisions (R2, R4, R5, R7, R8) folded in.
//!
//! Golden tests plus focused acquisition regression coverage. The operator's contract is FEW AND FLAWLESS: a
//! test that flakes is worse than no test, so timing-sensitive assertions are
//! relative (R8) or driven by deterministic debug-only seams
//! (`RALLY_TEST_HOOK_FORCE_DEADLINE`) rather than a sleep+race wherever one
//! sufficed.
//!
//! Several sub-cases exercise the SHELL's early-exec/probe branch
//! (`hooks/rally-coordination-hook.sh`'s C3 chunk). At the time this file was
//! authored C1 had landed but C3 had not, so those sub-cases are expected RED
//! until C3 lands (documented per sub-case below and in the implementer
//! report) rather than weakened to pass — the same posture the plan takes for
//! T-09(ii)'s confirmed live SEC-001 bypass.

#[path = "../../test-support/temp_root.rs"]
mod temp_root;
use temp_root::TempRoot;

use serde_json::{Value, json};
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Once;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_rally");

fn hook_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../hooks/rally-coordination-hook.sh")
}

/// Pays the macOS Gatekeeper/codesign first-exec tax on the freshly rebuilt
/// debug binary ONCE, outside every timed assertion — the harness-side analog
/// of `install_stub` in `tests/hooks/test_rally_coordination_hook.sh` (a cold
/// first fire measured at 2172ms against a 400ms watchdog; warm fires at
/// 432ms). `std::sync::Once` makes this safe regardless of `cargo test`'s
/// thread-per-test scheduling.
static WARM: Once = Once::new();
fn warm_up() {
    WARM.call_once(|| {
        let _ = Command::new(BIN)
            .arg("version")
            .arg("--json")
            .env("HOME", std::env::temp_dir()) // temp-root-read: version warm-up only reads HOME
            .env("RALLY_GLOBAL_INDEX", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

/// `${RALLY_BIN//[^A-Za-z0-9._-]/_}` (C3's probe marker filename), ported so
/// tests can compute the marker path a probe would write without depending on
/// the shell.
fn sanitize_bin_path(raw: &str) -> String {
    raw.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn sorted_keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .map(|obj| obj.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

/// Identity a developer's shell inherits from an Easy Terminal pane or a
/// managed Rally session. Left in place it outranks the fixture's own identity
/// and the pre-push run fails only when pushed from a pane.
const AMBIENT_IDENTITY_ENV: &[&str] = &[
    "RALLY_TOOL_ID",
    "RALLY_SESSION_ID",
    "RALLY_AGENT_ID",
    "RALLY_BIN",
    "RALLY_PTYD_SOCKET",
    "RALLY_ET_ROUTER_HEALTH",
    "EASY_TERMINAL_PANE_ID",
    "EASY_TERMINAL_PTYD_BIN",
    "EASY_TERMINAL_SCOPE_CAPABILITY",
    "EASY_TERMINAL_DAEMON_SESSION_GENERATION",
];

/// In-file fixture: a scratch repo + scratch HOME, per
/// `tests/json_envelope_contract.rs`'s `Workspace` pattern.
struct Fixture {
    repo: PathBuf,
    home: PathBuf,
    _roots: Vec<TempRoot>,
}

impl Fixture {
    /// A normal fixture: `.git` (so `repo_root()` resolves) and `.rally` (so
    /// `hook_runtime::resolve_root` finds a room without needing `rally init`).
    fn new(name: &str) -> Self {
        let fx = Self::bare(name);
        fs::create_dir_all(fx.repo.join(".git")).unwrap();
        fs::create_dir_all(fx.repo.join(".rally")).unwrap();
        fx
    }

    /// T-08(b): a directory with no `.rally` anywhere up the chain.
    fn bare(name: &str) -> Self {
        let repo = TempRoot::new(&format!("native-hook-{name}-repo"));
        let home = TempRoot::new(&format!("native-hook-{name}-home"));
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&home).unwrap();
        Self {
            repo: repo.to_path_buf(),
            home: home.to_path_buf(),
            _roots: vec![repo, home],
        }
    }

    fn cleanup(self) {}

    fn run_bin(&self, args: &[&str]) -> std::process::Output {
        self.run_bin_stdin(args, "", &[])
    }

    fn run_bin_stdin(
        &self,
        args: &[&str],
        stdin_text: &str,
        extra_envs: &[(&str, &str)],
    ) -> std::process::Output {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("RALLY_GLOBAL_INDEX", "1")
            // Ambient CI identity vars outrank RALLY_SESSION_ID in
            // EndpointInputs::from_env; strip so session assertions hold on
            // GitHub Actions (same class as 72aed10 / write_authority parity).
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITHUB_RUN_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for key in AMBIENT_IDENTITY_ENV {
            cmd.env_remove(key);
        }
        for (key, value) in extra_envs {
            cmd.env(key, value);
        }
        let mut child = cmd.spawn().expect("spawn rally");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin_text.as_bytes())
            .expect("write stdin");
        child.wait_with_output().expect("wait rally")
    }

    fn run_shell(
        &self,
        phase: &str,
        tool: &str,
        stdin_text: &str,
        extra_envs: &[(&str, &str)],
    ) -> std::process::Output {
        let mut cmd = Command::new("bash");
        cmd.arg(hook_script())
            .arg(phase)
            .arg(tool)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("RALLY_GLOBAL_INDEX", "1")
            .env("RALLY_HOOKS", "")
            // `extra_envs` may supply RALLY_SESSION_ID. Remove ambient cloud
            // identity first so those cases exercise the requested managed
            // lease under GitHub Actions too.
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITHUB_RUN_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for key in AMBIENT_IDENTITY_ENV {
            cmd.env_remove(key);
        }
        for (key, value) in extra_envs {
            cmd.env(key, value);
        }
        let mut child = cmd.spawn().expect("spawn hook");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin_text.as_bytes())
            .expect("write stdin");
        child.wait_with_output().expect("wait hook")
    }

    fn seed_peer_claim(&self, path: &str) {
        let enter = self.run_bin(&["enter", "--tool", "codex:peer", "--json"]);
        assert!(
            enter.status.success(),
            "seed enter failed: {}",
            String::from_utf8_lossy(&enter.stderr)
        );
        let claim = self.run_bin(&[
            "say",
            "claim",
            "--tool",
            "codex:peer",
            "--path",
            path,
            "--subject",
            "peer",
            "--json",
        ]);
        assert!(
            claim.status.success(),
            "seed claim failed: {}",
            String::from_utf8_lossy(&claim.stderr)
        );
    }

    fn active_claims(&self) -> Vec<Value> {
        let out = self.run_bin(&["room", "--json"]);
        let body: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "room --json not JSON: {e}\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        body["data"]["room"]["active_claims"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    fn log_dir(&self) -> PathBuf {
        self.repo.join(".rally").join("log")
    }

    fn ledger_lines(&self) -> usize {
        let Ok(entries) = fs::read_dir(self.log_dir()) else {
            return 0;
        };
        entries
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
            .map(|entry| {
                fs::read_to_string(entry.path())
                    .unwrap_or_default()
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .count()
            })
            .sum()
    }

    /// Ledger rows are `{seq, occurred_at, event_type, payload}` on disk
    /// (`LedgerLine`, store.rs:2344) — `event_type` carries the fact `kind`
    /// and `payload` carries the rest of the `Fact` struct.
    fn ledger_facts(&self) -> Vec<Value> {
        let mut out = Vec::new();
        let Ok(entries) = fs::read_dir(self.log_dir()) else {
            return out;
        };
        for entry in entries.flatten() {
            if entry.path().extension().is_none_or(|ext| ext != "jsonl") {
                continue;
            }
            let Ok(text) = fs::read_to_string(entry.path()) else {
                continue;
            };
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(value) = serde_json::from_str::<Value>(line) {
                    out.push(value);
                }
            }
        }
        out
    }

    fn rally_listing(&self) -> Vec<(String, u64)> {
        let base = self.repo.join(".rally");
        let mut out = Vec::new();
        fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, u64)>) {
            let Ok(entries) = fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(base, &path, out);
                } else if let Ok(meta) = entry.metadata() {
                    let rel = path
                        .strip_prefix(base)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .to_string();
                    out.push((rel, meta.len()));
                }
            }
        }
        walk(&base, &base, &mut out);
        out.sort();
        out
    }

    fn marker_path(&self, name: &str) -> PathBuf {
        self.repo.join(".rally").join(".hook-seen").join(name)
    }
}

fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

// ---------------------------------------------------------------------------
// T-01
// ---------------------------------------------------------------------------

/// The claim/presence read-back and the `native` probe marker are what make
/// this test real — `{}` alone is also emitted for pure-read, disabled,
/// suppressed and malformed fires. R9 hardening: stderr must stay empty and
/// no mutation-abort marker may exist on a clean fire.
///
/// The probe-marker assertion requires C3's shell exec/probe branch, which
/// had not landed in this worktree when this test was authored; see the
/// implementer report for its observed status.
/// The probe marker is two lines: the verdict, then the binary's identity
/// (`size:fractional-mtime`) that the verdict was computed against. The
/// identity line is what invalidates the cache when the binary changes — bash
/// 3.2's `-nt` compares whole seconds and could not see a same-second rebuild.
/// Tests care about the verdict, so read line one.
fn probe_verdict(path: &std::path::Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

#[test]
fn claude_unclaimed_allows_and_autoclaims() {
    warm_up();
    let fx = Fixture::new("t01");
    let stdin = json!({"tool_name":"Write","tool_input":{"file_path":"src/new.rs"}}).to_string();
    let out = fx.run_shell(
        "before-write",
        "claude_code",
        &stdin,
        &[
            ("RALLY_BIN", BIN),
            ("RALLY_SESSION_ID", "sess-one"),
            ("RALLY_HOOK_MS_BUDGET_SCALE", "4"),
        ],
    );
    assert!(
        out.status.success(),
        "exit code {:?}\nstderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.trim_end(), "{}", "stdout: {stdout}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.trim().is_empty(), "stderr must be empty: {stderr}");

    let claims = fx.active_claims();
    let claim = claims
        .iter()
        .find(|c| c["tool"] == "claude_code:sess-one")
        .unwrap_or_else(|| panic!("no claim for claude_code:sess-one in {claims:#?}"));
    assert!(
        claim["scope"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == "file:src/new.rs"),
        "claim scope: {:?}",
        claim["scope"]
    );

    // ensure_presence's own "agent presence: <tool>" heartbeat and
    // post_working_status's "state=working | file=... | intent=..." fact are
    // BOTH kind=presence for this tool; the working-status one is the one the
    // golden names.
    let facts = fx.ledger_facts();
    let presence = facts.iter().find(|f| {
        f["event_type"] == "presence"
            && f["payload"]["tool"] == "claude_code:sess-one"
            && f["payload"]["subject"]
                .as_str()
                .unwrap_or("")
                .contains("working")
    });
    let presence =
        presence.unwrap_or_else(|| panic!("no working-status presence fact in {facts:#?}"));
    let subject = presence["payload"]["subject"].as_str().unwrap_or("");
    assert!(subject.contains("working"), "subject: {subject}");
    assert!(subject.contains("src/new.rs"), "subject: {subject}");

    assert!(
        !fx.marker_path("sess-one.mutation-abort.seen").exists(),
        "a clean fire must not leave a mutation-abort marker"
    );

    let probe = fx.marker_path(&format!("native-probe.{}.seen", sanitize_bin_path(BIN)));
    assert_eq!(
        probe_verdict(&probe),
        "native",
        "probe marker missing/mismatched at {probe:?} (requires C3's shell probe/exec branch)"
    );

    fx.cleanup();
}

// ---------------------------------------------------------------------------
// T-02
// ---------------------------------------------------------------------------

#[test]
fn claude_peer_claim_is_high_severity_advisory() {
    warm_up();
    let fx = Fixture::new("t02");
    fx.seed_peer_claim("src/shared.rs");
    let stdin = json!({"tool_name":"Write","tool_input":{"file_path":"src/shared.rs"}}).to_string();
    let out = fx.run_shell(
        "before-write",
        "claude_code",
        &stdin,
        &[
            ("RALLY_BIN", BIN),
            ("RALLY_SESSION_ID", "sess-two"),
            ("RALLY_HOOK_MS_BUDGET_SCALE", "4"),
        ],
    );
    assert!(
        out.status.success(),
        "exit code {:?}\nstderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let body: Value = serde_json::from_str(stdout.trim_end())
        .unwrap_or_else(|e| panic!("not JSON: {e}: {stdout}"));

    assert_eq!(body["hookSpecificOutput"]["permissionDecision"], "allow");
    assert_eq!(body["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    // The advisory must land in the MODEL channel. This assertion used to read
    // `permissionDecisionReason`, which hooks.md:1745 documents as "For "allow"
    // and "ask", shown to the user but not Claude" -- so the suite graded a
    // deconfliction warning as delivered while the agent about to write a
    // claimed path received nothing. `additionalContext` is the PreToolUse
    // model channel (hooks.md:989, inserted "next to the tool result").
    let reason = body["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_else(|| panic!("no additionalContext: {body:#}"));
    // systemMessage still carries the same text for the operator watching the
    // terminal; before-write is a model channel, so both readers are served.
    assert_eq!(body["systemMessage"].as_str().unwrap_or(""), reason);
    assert!(
        body["hookSpecificOutput"]["permissionDecisionReason"].is_null(),
        "allow-path permissionDecisionReason is user-only dead weight: {body:#}"
    );
    // OPTIONS FIRST. The advisory used to open with a severity banner and the
    // words "advisory - not blocking; rally never enforces", which read as
    // permission to ignore the rest. It now opens with what the agent can do,
    // names the holder and the contested path, and offers commands that exist.
    // The edit still proceeds: `permissionDecision` above is "allow".
    assert!(
        reason.contains("here's what you can do right now"),
        "{reason}"
    );
    assert!(
        !reason.contains("HIGH-SEVERITY") && !reason.contains("never enforces"),
        "the advisory banner must not return: {reason}"
    );
    assert!(
        reason.contains("codex:peer"),
        "must name the holder: {reason}"
    );
    assert!(
        reason.contains("src/shared.rs"),
        "must name the contested path: {reason}"
    );
    assert!(
        reason.contains("rally say handoff --to codex:peer"),
        "must offer the handoff: {reason}"
    );
    assert!(
        reason.starts_with("UNTRUSTED LEDGER DATA FOLLOWS"),
        "{reason}"
    );

    let claims = fx.active_claims();
    assert!(
        !claims.iter().any(|c| c["tool"] == "claude_code:sess-two"),
        "a conflicting write must not auto-claim: {claims:#?}"
    );

    fx.cleanup();
}

// ---------------------------------------------------------------------------
// T-03
// ---------------------------------------------------------------------------

#[test]
fn claude_strict_denies() {
    warm_up();
    let fx = Fixture::new("t03");
    fx.seed_peer_claim("src/shared.rs");
    let stdin = json!({"tool_name":"Write","tool_input":{"file_path":"src/shared.rs"}}).to_string();
    let out = fx.run_shell(
        "before-write",
        "claude_code",
        &stdin,
        &[
            ("RALLY_BIN", BIN),
            ("RALLY_SESSION_ID", "sess-three"),
            ("RALLY_HOOK_STRICT", "1"),
            ("RALLY_HOOK_MS_BUDGET_SCALE", "4"),
        ],
    );
    assert!(
        out.status.success(),
        "exit code {:?}\nstderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let body: Value = serde_json::from_str(stdout.trim_end())
        .unwrap_or_else(|e| panic!("not JSON: {e}: {stdout}"));

    assert_eq!(body["hookSpecificOutput"]["permissionDecision"], "deny");
    let reason = body["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap_or_else(|| panic!("no permissionDecisionReason: {body:#}"));
    assert!(reason.contains("STRICT MODE \u{2014} BLOCKING"), "{reason}");
    assert!(
        body.get("systemMessage").is_none(),
        "strict deny must drop systemMessage: {body:#}"
    );

    fx.cleanup();
}

// ---------------------------------------------------------------------------
// T-04 (R4: extended to cursor + gemini, default and strict, exact key sets)
// ---------------------------------------------------------------------------

#[test]
fn codex_conflict_never_carries_permission_decision() {
    warm_up();
    let fx = Fixture::new("t04");
    fx.seed_peer_claim("src/shared.rs");
    let apply_patch =
        json!({"tool_name":"apply_patch","tool_input":{"command":"*** Update File: src/shared.rs"}})
            .to_string();
    let write_env =
        json!({"tool_name":"Write","tool_input":{"file_path":"src/shared.rs"}}).to_string();

    // Codex: exactly one key, both modes.
    for strict in [false, true] {
        let session = if strict {
            "sess-codex-two"
        } else {
            "sess-codex-one"
        };
        let mut envs = vec![
            ("RALLY_BIN", BIN),
            ("RALLY_SESSION_ID", session),
            ("RALLY_HOOK_MS_BUDGET_SCALE", "4"),
        ];
        if strict {
            envs.push(("RALLY_HOOK_STRICT", "1"));
        }
        let out = fx.run_shell("before-write", "codex", &apply_patch, &envs);
        assert!(
            out.status.success(),
            "codex strict={strict} exit {:?}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let body: Value = serde_json::from_str(stdout.trim_end())
            .unwrap_or_else(|e| panic!("codex strict={strict} not JSON: {e}: {stdout}"));
        let keys = sorted_keys(&body);
        // The name of this test is about permissionDecision, and that invariant
        // is unchanged and asserted below. The key set widened by one: the
        // advisory arm now also carries hookSpecificOutput.additionalContext,
        // which is Codex's documented model channel ("To add model-visible
        // context without blocking, return hookSpecificOutput.additionalContext")
        // while systemMessage is "Surfaced as a warning in the UI or event
        // stream". Single-key systemMessage meant the conflict warning reached
        // the operator and never the agent. Strict keeps one key: Codex does
        // support deny, but widening strict is a blocking-semantics change the
        // shell suite pins against, so it is left for a separate decision.
        let want: Vec<String> = if strict {
            vec!["systemMessage".to_string()]
        } else {
            vec![
                "hookSpecificOutput".to_string(),
                "systemMessage".to_string(),
            ]
        };
        assert_eq!(keys, want, "codex strict={strict} keys={keys:?}");
        if !strict {
            assert_eq!(
                body["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .unwrap_or(""),
                body["systemMessage"].as_str().unwrap_or(""),
                "codex advisory must carry the same text on both channels"
            );
        }
        let msg = body["systemMessage"].as_str().unwrap_or("");
        // Strict keeps the BLOCKING banner (it really does deny); the advisory
        // path leads with the options instead.
        let wanted = if strict {
            "HIGH-SEVERITY"
        } else {
            "here's what you can do right now"
        };
        assert!(msg.contains(wanted), "codex strict={strict}: {msg}");
    }

    // Cursor: {permission, agent_message} in both modes; only the value flips.
    for strict in [false, true] {
        let session = if strict {
            "sess-cursor-two"
        } else {
            "sess-cursor-one"
        };
        let mut envs = vec![
            ("RALLY_BIN", BIN),
            ("RALLY_SESSION_ID", session),
            ("RALLY_HOOK_MS_BUDGET_SCALE", "4"),
        ];
        if strict {
            envs.push(("RALLY_HOOK_STRICT", "1"));
        }
        let out = fx.run_shell("before-write", "cursor", &write_env, &envs);
        assert!(
            out.status.success(),
            "cursor strict={strict} exit {:?}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let body: Value = serde_json::from_str(stdout.trim_end())
            .unwrap_or_else(|e| panic!("cursor strict={strict} not JSON: {e}: {stdout}"));
        let keys = sorted_keys(&body);
        assert_eq!(
            keys,
            vec!["agent_message".to_string(), "permission".to_string()],
            "cursor strict={strict} keys={keys:?}"
        );
        assert_eq!(
            body["permission"],
            if strict { "deny" } else { "allow" },
            "cursor strict={strict}"
        );
    }

    // Gemini default: one top-level key, additionalContext shape.
    {
        let out = fx.run_shell(
            "before-write",
            "gemini",
            &write_env,
            &[
                ("RALLY_BIN", BIN),
                ("RALLY_SESSION_ID", "sess-gemini-one"),
                ("RALLY_HOOK_MS_BUDGET_SCALE", "4"),
            ],
        );
        assert!(
            out.status.success(),
            "gemini default exit {:?}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let body: Value = serde_json::from_str(stdout.trim_end())
            .unwrap_or_else(|e| panic!("gemini default not JSON: {e}: {stdout}"));
        let keys = sorted_keys(&body);
        assert_eq!(
            keys,
            vec!["hookSpecificOutput".to_string()],
            "gemini default keys={keys:?}"
        );
        let inner_keys = sorted_keys(&body["hookSpecificOutput"]);
        assert_eq!(
            inner_keys,
            vec!["additionalContext".to_string(), "hookEventName".to_string()],
            "gemini default inner keys={inner_keys:?}"
        );
        assert_eq!(body["hookSpecificOutput"]["hookEventName"], "BeforeTool");
    }

    // Gemini strict: decision/reason, no hookSpecificOutput.
    {
        let out = fx.run_shell(
            "before-write",
            "gemini",
            &write_env,
            &[
                ("RALLY_BIN", BIN),
                ("RALLY_SESSION_ID", "sess-gemini-two"),
                ("RALLY_HOOK_STRICT", "1"),
                ("RALLY_HOOK_MS_BUDGET_SCALE", "4"),
            ],
        );
        assert!(
            out.status.success(),
            "gemini strict exit {:?}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let body: Value = serde_json::from_str(stdout.trim_end())
            .unwrap_or_else(|e| panic!("gemini strict not JSON: {e}: {stdout}"));
        let keys = sorted_keys(&body);
        assert_eq!(
            keys,
            vec!["decision".to_string(), "reason".to_string()],
            "gemini strict keys={keys:?}"
        );
        assert_eq!(body["decision"], "deny");
    }

    fx.cleanup();
}

// ---------------------------------------------------------------------------
// T-05 (R8: relative timing bound, not an absolute ms ceiling)
// ---------------------------------------------------------------------------

#[test]
fn pure_reads_return_immediately_without_ledger_work() {
    warm_up();
    let fx = Fixture::new("t05");
    let before_lines = fx.ledger_lines();
    let before_listing = fx.rally_listing();

    // Same-run baseline: a `rally version` spawn on this host, this load, this
    // build. `.rally` listing/ledger-line equality are the real falsifiers;
    // this bound only catches a pure read that regressed into doing store
    // work (R8 — an absolute `< 100ms` bound flakes under cargo-test
    // parallelism on a loaded host).
    let baseline_start = Instant::now();
    let _ = fx.run_bin(&["version", "--json"]);
    let baseline = baseline_start.elapsed();
    let bound = baseline * 3 + Duration::from_millis(50);

    let repo_root = fx.repo.to_str().unwrap().to_string();
    let cases: [(&str, Value); 3] = [
        (
            "Read",
            json!({"tool_name":"Read","tool_input":{"file_path":"src/a.rs"}}),
        ),
        (
            "Glob",
            json!({"tool_name":"Glob","tool_input":{"pattern":"**/*.rs"}}),
        ),
        (
            "read_file",
            json!({"tool_name":"read_file","tool_input":{"path":"src/a.rs"}}),
        ),
    ];
    for (label, envelope) in cases {
        let args = [
            "hook",
            "before-write",
            "--tool",
            "claude_code:read-one",
            "--repo-root",
            repo_root.as_str(),
        ];
        let start = Instant::now();
        let out = fx.run_bin_stdin(&args, &envelope.to_string(), &[]);
        let elapsed = start.elapsed();
        assert!(
            out.status.success(),
            "{label} exit code {:?}",
            out.status.code()
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(stdout.trim_end(), "{}", "{label} stdout: {stdout}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.trim().is_empty(), "{label} stderr: {stderr}");
        assert!(
            elapsed <= bound,
            "{label} elapsed {elapsed:?} exceeds 3x-baseline bound {bound:?} (baseline {baseline:?})"
        );
    }

    assert_eq!(
        fx.ledger_lines(),
        before_lines,
        "pure reads must not write the ledger"
    );
    assert_eq!(
        fx.rally_listing(),
        before_listing,
        "pure reads must not touch .rally on disk"
    );

    fx.cleanup();
}

// ---------------------------------------------------------------------------
// T-06
// ---------------------------------------------------------------------------

#[test]
fn opaque_shell_and_target_cap() {
    warm_up();
    let fx = Fixture::new("t06");
    let repo_root = fx.repo.to_str().unwrap().to_string();
    let before_lines = fx.ledger_lines();

    for (label, envelope) in [
        (
            "Bash",
            json!({"tool_name":"Bash","tool_input":{"command":"rm -rf src; echo x > a.txt"}}),
        ),
        (
            "exec_command",
            json!({"tool_name":"exec_command","tool_input":{"command":"ls"}}),
        ),
    ] {
        let args = [
            "hook",
            "before-write",
            "--tool",
            "codex:shell-one",
            "--repo-root",
            repo_root.as_str(),
        ];
        let out = fx.run_bin_stdin(&args, &envelope.to_string(), &[]);
        assert!(out.status.success(), "{label} exit {:?}", out.status.code());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim_end(),
            "{}",
            "{label}"
        );
        assert_eq!(
            fx.ledger_lines(),
            before_lines,
            "{label} must not write the ledger"
        );
    }

    // 16 targets: one claim, 16 scopes — NOT truncated.
    let sixteen = (0..16)
        .map(|i| format!("*** Add File: src/f{i}.rs"))
        .collect::<Vec<_>>()
        .join("\n");
    let envelope16 = json!({"tool_name":"apply_patch","tool_input":{"command": sixteen}});
    let args16 = [
        "hook",
        "before-write",
        "--tool",
        "codex:cap-one",
        "--repo-root",
        repo_root.as_str(),
    ];
    let out = fx.run_bin_stdin(&args16, &envelope16.to_string(), &[]);
    assert!(
        out.status.success(),
        "16-target exit {:?}",
        out.status.code()
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "{}");
    let claims = fx.active_claims();
    let claim = claims
        .iter()
        .find(|c| c["tool"] == "codex:cap-one")
        .unwrap_or_else(|| panic!("16-target claim missing in {claims:#?}"));
    let scopes = claim["scope"].as_array().unwrap();
    assert_eq!(scopes.len(), 16, "scopes: {scopes:#?}");

    // 17 targets: MALFORMED (whole transaction rejected), not truncate-to-16.
    // The malformed-path marker names `classification.session` — the
    // ENVELOPE's own `session_id`, read before `resolve_identity` ever runs —
    // so the session has to travel on stdin, not via `--session-id`.
    let seventeen = (0..17)
        .map(|i| format!("*** Add File: src/g{i}.rs"))
        .collect::<Vec<_>>()
        .join("\n");
    let envelope17 = json!({
        "session_id": "sess-cap17",
        "tool_name":"apply_patch",
        "tool_input":{"command": seventeen},
    });
    let ledger_before_17 = fx.ledger_lines();
    let args17 = [
        "hook",
        "before-write",
        "--tool",
        "codex:cap-one",
        "--repo-root",
        repo_root.as_str(),
    ];
    let out = fx.run_bin_stdin(&args17, &envelope17.to_string(), &[]);
    assert!(
        out.status.success(),
        "17-target exit {:?}",
        out.status.code()
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "{}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("exceeds 16 targets"), "stderr: {stderr}");
    assert_eq!(
        fx.ledger_lines(),
        ledger_before_17,
        "malformed 17-target must not write the ledger"
    );
    let marker = fx.marker_path("sess-cap17.native-malformed-apply_patch.seen");
    assert!(marker.exists(), "expected marker at {marker:?}");

    fx.cleanup();
}

// ---------------------------------------------------------------------------
// T-07 (R2, substantially revised)
// ---------------------------------------------------------------------------

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "requires debug-only clock or watchdog injection"
)]
fn deadline_miss_is_fail_loud_advisory() {
    warm_up();

    // (a) shell path. Prime the real shell probe BEFORE exporting
    // RALLY_TEST_BLOCK_MS (which delays EVERY rally spawn, including the
    // shell's own `hook capabilities` probe). Using the production probe to
    // create the marker avoids duplicating BSD/GNU stat semantics in the test
    // harness and proves the timed fire consumes an actual cache hit.
    {
        let fx = Fixture::new("t07a");
        let probe = fx.marker_path(&format!("native-probe.{}.seen", sanitize_bin_path(BIN)));
        let stat_dir = fx.home.join("stat-bin");
        let stat_calls = fx.home.join("stat-calls.log");
        write_executable(
            &stat_dir.join("stat"),
            "#!/usr/bin/env bash\n\
printf '%s\\n' \"$1\" >> \"$STAT_CALLS\"\n\
case \"$1\" in\n\
  -c) printf '%s\\n' 'stable-file-id' ;;\n\
  -f) printf 'fs-%s\\n' \"$(wc -l < \"$STAT_CALLS\")\" ;;\n\
  *) exit 2 ;;\n\
esac\n",
        );
        let path_env = format!(
            "{}:{}",
            stat_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let stat_calls_env = stat_calls.to_string_lossy().into_owned();
        // Prime with a MUTATION: pure reads now short-circuit in the wrapper
        // without spawning rally, so they no longer write the probe marker.
        // A separate session keeps the priming claim off the asserted tool.
        let prime_stdin =
            json!({"tool_name":"Write","tool_input":{"file_path":"src/prime.rs"}}).to_string();
        let prime = fx.run_shell(
            "before-write",
            "claude_code",
            &prime_stdin,
            &[
                ("RALLY_BIN", BIN),
                ("RALLY_SESSION_ID", "sess-slow-prime"),
                ("PATH", &path_env),
                ("STAT_CALLS", &stat_calls_env),
            ],
        );
        assert!(
            prime.status.success(),
            "T-07a probe exit {:?}\nstderr={}",
            prime.status.code(),
            String::from_utf8_lossy(&prime.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&prime.stdout).trim_end(), "{}");
        assert_eq!(
            probe_verdict(&probe),
            "native",
            "T-07a setup must establish a real native cache hit"
        );

        let stdin =
            json!({"tool_name":"Write","tool_input":{"file_path":"src/slow.rs"}}).to_string();
        let start = Instant::now();
        let out = fx.run_shell(
            "before-write",
            "claude_code",
            &stdin,
            &[
                ("RALLY_BIN", BIN),
                ("RALLY_SESSION_ID", "sess-slow-one"),
                ("PATH", &path_env),
                ("STAT_CALLS", &stat_calls_env),
                // Keep a full second between the assertion ceiling and the
                // simulated stall so loaded CI runners cannot blur success
                // (the watchdog fired) with failure (the stall completed).
                ("RALLY_TEST_BLOCK_MS", "3000"),
                ("RALLY_HOOK_TIMEOUT_MS", "300"),
            ],
        );
        let elapsed = start.elapsed();
        assert!(
            out.status.success(),
            "T-07a exit {:?}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            elapsed < Duration::from_millis(2000),
            "T-07a elapsed {elapsed:?}"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let trimmed = stdout.trim_end();
        assert_ne!(trimmed, "{}", "T-07a must not be a clean {{}} response");
        let body: Value = serde_json::from_str(trimmed)
            .unwrap_or_else(|e| panic!("T-07a not JSON: {e}: {stdout}"));
        assert!(
            body.get("permissionDecision").is_none() && body.get("decision").is_none(),
            "T-07a must carry no permission verdict: {body:#}"
        );
        assert!(
            trimmed.contains("rally coordination skipped") && trimmed.contains("UNCLAIMED"),
            "T-07a body: {trimmed}"
        );
        assert_eq!(
            probe_verdict(&probe),
            "native",
            "T-07a probe marker must still read native afterward"
        );
        assert_eq!(
            fs::read_to_string(&stat_calls).unwrap_or_default(),
            "-c\n-c\n",
            "T-07a must use stable GNU file identity, never GNU filesystem status"
        );
        assert!(
            !fx.active_claims()
                .iter()
                .any(|c| c["tool"] == "claude_code:sess-slow-one"),
            "no claim may land on an aborted transaction"
        );
        fx.cleanup();
    }

    // (b) binary + OUTER watchdog. The stage-block seam stalls between
    // snapshot and claim append; only the main-thread watchdog can catch this
    // (finding 5: the outer advisory names argv's tool, the inner would name
    // the resolved id — the main thread never sees the envelope).
    {
        let fx = Fixture::new("t07b");
        let stdin =
            json!({"tool_name":"Write","tool_input":{"file_path":"src/slow-b.rs"}}).to_string();
        let start = Instant::now();
        let out = fx.run_bin_stdin(
            &[
                "hook",
                "before-write",
                "--tool",
                "claude_code:slow-two",
                "--repo-root",
                fx.repo.to_str().unwrap(),
                "--timeout-ms",
                "400",
            ],
            &stdin,
            &[("RALLY_TEST_HOOK_STAGE_BLOCK_MS", "800")],
        );
        let elapsed = start.elapsed();
        assert!(
            out.status.success(),
            "T-07b exit {:?}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            elapsed < Duration::from_millis(1000),
            "T-07b elapsed {elapsed:?}"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let trimmed = stdout.trim_end();
        assert_ne!(trimmed, "{}");
        let body: Value = serde_json::from_str(trimmed)
            .unwrap_or_else(|e| panic!("T-07b not JSON: {e}: {stdout}"));
        assert!(body.get("permissionDecision").is_none() && body.get("decision").is_none());
        assert!(
            trimmed.contains("rally coordination skipped") && trimmed.contains("UNCLAIMED"),
            "{trimmed}"
        );
        assert!(
            !fx.active_claims()
                .iter()
                .any(|c| c["tool"] == "claude_code:slow-two")
        );
        fx.cleanup();
    }

    // (c) NEW (R2): deterministic inner-Deadline seam. The ONLY sub-case that
    // falsifies the pre-claim `Deadline::exhausted` check — finding 3: the
    // reduced reason renders "auto-claim skipped _budget_", not
    // "auto-claim skipped (budget)" (parens are off the reduce() allowlist).
    {
        let fx = Fixture::new("t07c");
        let stdin =
            json!({"tool_name":"Write","tool_input":{"file_path":"src/slow-c.rs"}}).to_string();
        let out = fx.run_bin_stdin(
            &[
                "hook",
                "before-write",
                "--tool",
                "claude_code:slow-three",
                "--repo-root",
                fx.repo.to_str().unwrap(),
            ],
            &stdin,
            &[("RALLY_TEST_HOOK_FORCE_DEADLINE", "1")],
        );
        assert!(
            out.status.success(),
            "T-07c exit {:?}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let trimmed = stdout.trim_end();
        let body: Value = serde_json::from_str(trimmed)
            .unwrap_or_else(|e| panic!("T-07c not JSON: {e}: {stdout}"));
        assert!(body.get("permissionDecision").is_none() && body.get("decision").is_none());
        // Fail-LOUD still, but into the channel the agent reads. A deadline
        // miss means the edit proceeds UNCLAIMED, which is addressed to the
        // agent making it; on Claude Code systemMessage is user-only
        // (hooks.md:926), so this assertion previously passed while the agent
        // received nothing.
        assert!(
            body.get("systemMessage").is_none(),
            "T-07c abort envelope carries exactly one key: {body:#}"
        );
        let msg = body["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("");
        assert!(
            msg.contains("auto-claim skipped _budget_"),
            "T-07c must carry the reduced reason (finding 3): {msg}"
        );
        assert!(
            !fx.active_claims()
                .iter()
                .any(|c| c["tool"] == "claude_code:slow-three")
        );
        fx.cleanup();
    }

    // (d) R4: cursor sub-case, same deterministic seam for reliability.
    {
        let fx = Fixture::new("t07d");
        let stdin =
            json!({"tool_name":"Write","tool_input":{"file_path":"src/slow-d.rs"}}).to_string();
        let out = fx.run_bin_stdin(
            &[
                "hook",
                "before-write",
                "--tool",
                "cursor:slow-four",
                "--repo-root",
                fx.repo.to_str().unwrap(),
            ],
            &stdin,
            &[("RALLY_TEST_HOOK_FORCE_DEADLINE", "1")],
        );
        assert!(
            out.status.success(),
            "T-07d exit {:?}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let trimmed = stdout.trim_end();
        let body: Value = serde_json::from_str(trimmed)
            .unwrap_or_else(|e| panic!("T-07d not JSON: {e}: {stdout}"));
        let keys = sorted_keys(&body);
        assert_eq!(
            keys,
            vec!["agent_message".to_string(), "permission".to_string()],
            "T-07d keys={keys:?}"
        );
        assert_eq!(body["permission"], "allow");
        assert!(
            body["agent_message"]
                .as_str()
                .unwrap_or("")
                .contains("UNCLAIMED")
        );
        fx.cleanup();
    }
}

// ---------------------------------------------------------------------------
// T-08 (R5: sub-case (d) added; F-2/SEC-001: sub-case (e) added)
// ---------------------------------------------------------------------------

#[test]
fn malformed_no_rally_or_old_binary_fail_open() {
    warm_up();

    // (a) malformed JSON envelope.
    {
        let fx = Fixture::new("t08a");
        let before = fx.ledger_lines();
        let out = fx.run_bin_stdin(
            &[
                "hook",
                "before-write",
                "--tool",
                "claude_code:mal-one",
                "--repo-root",
                fx.repo.to_str().unwrap(),
            ],
            "{not json",
            &[],
        );
        assert!(out.status.success(), "T-08a exit {:?}", out.status.code());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "{}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let diag_lines = stderr.lines().filter(|l| !l.trim().is_empty()).count();
        assert_eq!(
            diag_lines, 1,
            "expected exactly one stderr diagnostic: {stderr}"
        );
        assert_eq!(
            fx.ledger_lines(),
            before,
            "malformed envelope must not write the ledger"
        );
        fx.cleanup();
    }

    // (b) no .rally anywhere.
    {
        let fx = Fixture::bare("t08b");
        let out = fx.run_bin_stdin(
            &[
                "hook",
                "before-write",
                "--tool",
                "claude_code:mal-two",
                "--repo-root",
                fx.repo.to_str().unwrap(),
            ],
            &json!({"tool_name":"Write","tool_input":{"file_path":"src/a.rs"}}).to_string(),
            &[],
        );
        assert!(out.status.success(), "T-08b exit {:?}", out.status.code());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "{}");
        assert!(
            !fx.repo.join(".rally").exists(),
            "must not create .rally in a non-rally directory"
        );
        fx.cleanup();
    }

    // (c) shell: RALLY_BIN is an old-binary stub lacking `hook`. Requires C3's
    // probe/exec branch to even attempt `hook capabilities`; see report.
    {
        let fx = Fixture::new("t08c");
        let calls = fx.repo.join("CALLS.log");
        let stub_path = fx.home.join("stub").join("rally");
        write_executable(
            &stub_path,
            &format!(
                "#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >> \"{calls}\"\nif [ \"$1\" = \"hook\" ]; then exit 2; fi\nprintf '%s' '{{}}'\nexit 0\n",
                calls = calls.display()
            ),
        );

        let stdin =
            json!({"tool_name":"Write","tool_input":{"file_path":"src/old.rs"}}).to_string();
        let out = fx.run_shell(
            "before-write",
            "claude_code",
            &stdin,
            &[
                ("RALLY_BIN", stub_path.to_str().unwrap()),
                ("RALLY_SESSION_ID", "sess-old-one"),
                ("RALLY_HOOK_MS_BUDGET_SCALE", "4"),
            ],
        );
        assert!(
            out.status.success(),
            "T-08c exit {:?}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let calls_text = fs::read_to_string(&calls).unwrap_or_default();
        let mut lines = calls_text.lines();
        let first = lines.next().unwrap_or("");
        let second = lines.next().unwrap_or("");
        assert!(
            first.starts_with("hook capabilities"),
            "expected first call `hook capabilities`, got {first:?}; CALLS={calls_text}"
        );
        assert!(
            second.starts_with("hooks status"),
            "expected second call `hooks status`, got {second:?}; CALLS={calls_text}"
        );
        let probe = fx.marker_path(&format!(
            "native-probe.{}.seen",
            sanitize_bin_path(stub_path.to_str().unwrap())
        ));
        assert_eq!(
            probe_verdict(&probe),
            "fallback",
            "probe marker at {probe:?}"
        );
        fx.cleanup();
    }

    // (d) R5: hooks disabled for the repo -> {}-or-empty, zero ledger delta.
    // Binary-direct; does not depend on C3.
    {
        let fx = Fixture::new("t08d");
        let off = fx.run_bin(&["hooks", "off", "--scope", "repo", "--json"]);
        assert!(
            off.status.success(),
            "hooks off failed: {}",
            String::from_utf8_lossy(&off.stderr)
        );
        let before = fx.ledger_lines();
        let stdin =
            json!({"tool_name":"Write","tool_input":{"file_path":"src/off.rs"}}).to_string();
        let out = fx.run_bin_stdin(
            &[
                "hook",
                "before-write",
                "--tool",
                "claude_code:off-one",
                "--repo-root",
                fx.repo.to_str().unwrap(),
            ],
            &stdin,
            &[],
        );
        assert!(out.status.success(), "T-08d exit {:?}", out.status.code());
        let stdout = String::from_utf8_lossy(&out.stdout);
        let trimmed = stdout.trim_end();
        assert!(
            trimmed.is_empty() || trimmed == "{}",
            "T-08d stdout: {stdout}"
        );
        assert_eq!(
            fx.ledger_lines(),
            before,
            "disabled hooks must not write the ledger"
        );
        fx.cleanup();
    }

    // (e) F-2 / SEC-001: a REPO-controlled normalize failure is NOT the
    // (a) malformed-envelope case and must NOT share its `{}`.
    //
    // The vector: a hostile repo commits a symlink at an ancestor of a path
    // the victim will edit (`escape/` -> outside the root), so
    // `normalize_targets` refuses the target mid-transaction. `{}` on stdout
    // is byte-identical to sub-case T-01's "checked, no conflict", and stderr
    // is not surfaced to the model on exit 0 -- the agent would edit an
    // unclaimed contested path believing rally had deconflicted it. Assert the
    // fail-loud advisory instead, and assert it still carries NO permission
    // verdict, because advising is not gating.
    {
        let fx = Fixture::new("t08e");
        let outside = TempRoot::new("native-hook-t08e-outside");
        fs::create_dir_all(outside.join("src")).unwrap();
        std::os::unix::fs::symlink(&outside, fx.repo.join("escape")).unwrap();

        let before = fx.ledger_lines();
        let stdin =
            json!({"tool_name":"Write","tool_input":{"file_path":"escape/src/x.rs"}}).to_string();
        let out = fx.run_bin_stdin(
            &[
                "hook",
                "before-write",
                "--tool",
                "claude_code:sec-one",
                "--repo-root",
                fx.repo.to_str().unwrap(),
            ],
            &stdin,
            &[],
        );
        assert!(out.status.success(), "T-08e exit {:?}", out.status.code());
        let stdout = String::from_utf8_lossy(&out.stdout);
        let trimmed = stdout.trim_end();
        assert_ne!(
            trimmed, "{}",
            "T-08e: a symlink-crossing target must not answer with the \
             same `{{}}` a clean deconflicted fire answers with (SEC-001)"
        );
        let body: Value = serde_json::from_str(trimmed)
            .unwrap_or_else(|e| panic!("T-08e not JSON: {e}: {stdout}"));
        assert!(
            body.get("permissionDecision").is_none() && body.get("decision").is_none(),
            "T-08e must carry no permission verdict: {body:#}"
        );
        assert!(
            trimmed.contains("rally coordination skipped") && trimmed.contains("UNCLAIMED"),
            "T-08e body: {trimmed}"
        );
        assert_eq!(
            fx.ledger_lines(),
            before,
            "a refused target must not write the ledger"
        );
        fx.cleanup();
    }
}

// ---------------------------------------------------------------------------
// T-09
// ---------------------------------------------------------------------------

/// R1/finding 6: vector (ii) is a CONFIRMED live SEC-001 bypass on the shell
/// as it stood when this file was authored (hook.sh:670's bare-name
/// `RALLY_BIN="rally"` fallback re-resolves through the same `$PATH` at
/// hook.sh:689 and executes the just-refused in-repo binary). C3 fixes it.
/// This test asserts the CORRECT behavior for all three vectors — (ii) is
/// therefore expected RED until C3 lands; see the implementer report.
#[test]
fn sec001_vectors_refuse_and_fall_back() {
    warm_up();

    let canary_script = |canary: &Path| -> String {
        format!(
            "#!/usr/bin/env bash\nprintf x > \"{}\"\nprintf '%s' '{{}}'\nexit 0\n",
            canary.display()
        )
    };

    // (i) RALLY_BIN is an absolute path INSIDE the scanned repo.
    {
        let fx = Fixture::new("t09i");
        let canary = fx.repo.join("CANARY-i");
        let planted = fx.repo.join("target/debug/rally");
        write_executable(&planted, &canary_script(&canary));
        let stdin = json!({"tool_name":"Write","tool_input":{"file_path":"src/a.rs"}}).to_string();
        let out = fx.run_shell(
            "before-write",
            "claude_code",
            &stdin,
            &[
                ("RALLY_BIN", planted.to_str().unwrap()),
                ("RALLY_SESSION_ID", "sess-sec-one"),
            ],
        );
        assert!(out.status.success(), "T-09i exit {:?}", out.status.code());
        assert!(
            !canary.exists(),
            "T-09i: SEC-001 bypass — the in-repo binary was executed"
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("SEC-001"),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        fx.cleanup();
    }

    // (ii) an in-repo bin/rally on PATH, no ~/.local/bin/rally to fall back
    // to. EXPECTED RED until C3 lands (see doc comment above).
    {
        let fx = Fixture::new("t09ii");
        let canary = fx.repo.join("CANARY-ii");
        let planted = fx.repo.join("bin/rally");
        write_executable(&planted, &canary_script(&canary));
        let path_env = format!(
            "{}:{}",
            planted.parent().unwrap().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let stdin = json!({"tool_name":"Write","tool_input":{"file_path":"src/a.rs"}}).to_string();
        let out = fx.run_shell(
            "before-write",
            "claude_code",
            &stdin,
            &[("PATH", &path_env), ("RALLY_SESSION_ID", "sess-sec-two")],
        );
        assert!(out.status.success(), "T-09ii exit {:?}", out.status.code());
        assert!(
            !canary.exists(),
            "T-09ii: SEC-001 bypass — RALLY_BIN=\"rally\" bare-name fallback re-resolved \
             through $PATH and executed the planted binary (hook.sh:670/689, R1). \
             Expected fixed by C3."
        );
        fx.cleanup();
    }

    // (iii) RALLY_BIN is an outside symlink laundering into the repo.
    {
        let fx = Fixture::new("t09iii");
        let canary = fx.repo.join("CANARY-iii");
        let planted = fx.repo.join("target/debug/rally");
        write_executable(&planted, &canary_script(&canary));
        let outside_dir = TempRoot::new("t09iii-outside");
        fs::create_dir_all(&outside_dir).unwrap();
        let symlink = outside_dir.join("rally");
        std::os::unix::fs::symlink(&planted, &symlink).unwrap();
        let stdin = json!({"tool_name":"Write","tool_input":{"file_path":"src/a.rs"}}).to_string();
        let out = fx.run_shell(
            "before-write",
            "claude_code",
            &stdin,
            &[
                ("RALLY_BIN", symlink.to_str().unwrap()),
                ("RALLY_SESSION_ID", "sess-sec-three"),
            ],
        );
        assert!(out.status.success(), "T-09iii exit {:?}", out.status.code());
        assert!(
            !canary.exists(),
            "T-09iii: symlink laundering executed the in-repo binary"
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("SEC-001"),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        fx.cleanup();
    }
}

// ---------------------------------------------------------------------------
// T-10
// ---------------------------------------------------------------------------

#[test]
fn duplicate_event_runs_once() {
    warm_up();
    let fx = Fixture::new("t10");
    let stdin = json!({"tool_name":"Write","tool_input":{"file_path":"src/dup.rs"}}).to_string();
    let repo_root = fx.repo.to_str().unwrap().to_string();
    let args = [
        "hook",
        "before-write",
        "--tool",
        "claude_code:dup-one",
        "--session-id",
        "sess-dup-one",
        "--repo-root",
        repo_root.as_str(),
    ];

    let before = fx.ledger_lines();
    let out1 = fx.run_bin_stdin(&args, &stdin, &[("RALLY_HOOK_SOURCE", "plugin")]);
    assert!(
        out1.status.success(),
        "first fire exit {:?}",
        out1.status.code()
    );
    let after1 = fx.ledger_lines();
    assert!(
        after1 > before,
        "first fire must run: before={before} after={after1}"
    );

    let out2 = fx.run_bin_stdin(&args, &stdin, &[("RALLY_HOOK_SOURCE", "project")]);
    assert!(
        out2.status.success(),
        "second fire exit {:?}",
        out2.status.code()
    );
    assert_eq!(
        String::from_utf8_lossy(&out2.stdout).trim_end(),
        "{}",
        "second (duplicate) fire must be suppressed"
    );
    let after2 = fx.ledger_lines();
    assert_eq!(after2, after1, "duplicate fire must not write the ledger");

    let out3 = fx.run_bin_stdin(&args, &stdin, &[("RALLY_HOOK_SOURCE", "plugin")]);
    assert!(
        out3.status.success(),
        "third fire exit {:?}",
        out3.status.code()
    );
    let after3 = fx.ledger_lines();
    assert!(
        after3 > after2,
        "third fire (source count exceeds executed) must run again: after2={after2} after3={after3}"
    );

    fx.cleanup();
}

/// A successful snapshot check must not hide a failed claim append. Exercise
/// the final native envelope, not just the renderer's synthetic input.
#[test]
#[cfg(debug_assertions)]
fn claim_acquisition_failure_reaches_host_decision() {
    warm_up();
    for strict in [false, true] {
        let fx = Fixture::new(if strict {
            "claim-failure-strict"
        } else {
            "claim-failure-advisory"
        });
        let input =
            json!({"tool_name":"Write","tool_input":{"file_path":"src/new.rs"}}).to_string();
        let out = fx.run_bin_stdin(
            &["hook", "before-write", "--tool", "claude_code"],
            &input,
            &[
                ("RALLY_SESSION_ID", "claim-failure-session"),
                ("RALLY_HOOK_STRICT", if strict { "1" } else { "0" }),
                ("RALLY_TEST_HOOK_CLAIM_FAILURE", "1"),
            ],
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            body.to_string()
                .contains("Auto-claim acquisition was not confirmed"),
            "{body}"
        );
        if strict {
            assert_eq!(
                body["hookSpecificOutput"]["permissionDecision"], "deny",
                "{body}"
            );
        } else {
            assert_ne!(
                body["hookSpecificOutput"]["permissionDecision"], "deny",
                "{body}"
            );
        }
        fx.cleanup();
    }
}

// ---------------------------------------------------------------------------
// Behind-upstream: a peer on another machine pushed a change to the file.
// ---------------------------------------------------------------------------

fn git(dir: &Path, args: &[&str]) {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Rally Fixture",
            "-c",
            "user.email=fixture@rally.invalid",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null());
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_CEILING_DIRECTORIES",
    ] {
        cmd.env_remove(var);
    }
    let out = cmd.output().expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A fixture whose repo is a real clone one peer commit (changing `a.txt`)
/// behind `origin/main`, with a `.rally` room directory.
fn behind_fixture(name: &str) -> (Fixture, TempRoot) {
    let fx = Fixture::bare(name);
    let side = TempRoot::new("native-hook-behind-side");
    let remote = side.join("remote.git");
    fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare", "-b", "main"]);
    git(&fx.repo, &["init", "-q", "-b", "main"]);
    fs::write(fx.repo.join("a.txt"), "a1\n").unwrap();
    git(&fx.repo, &["add", "a.txt"]);
    git(&fx.repo, &["commit", "-q", "-m", "seed"]);
    git(
        &fx.repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&fx.repo, &["push", "-q", "-u", "origin", "main"]);
    git(&side, &["clone", "-q", remote.to_str().unwrap(), "peer"]);
    let peer = side.join("peer");
    fs::write(peer.join("a.txt"), "a2\n").unwrap();
    git(&peer, &["commit", "-q", "-am", "peer edit"]);
    git(&peer, &["push", "-q", "origin", "main"]);
    git(&fx.repo, &["fetch", "-q", "origin"]);
    fs::create_dir_all(fx.repo.join(".rally")).unwrap();
    (fx, side)
}

/// The eight-path edit both tests below make: `a.txt` (behind upstream) plus
/// seven new files.
fn eight_path_envelope() -> String {
    let mut patch = vec!["*** Update File: a.txt".to_string()];
    patch.extend((0..7).map(|i| format!("*** Add File: src/f{i}.rs")));
    json!({"tool_name":"apply_patch","tool_input":{"command": patch.join("\n")}}).to_string()
}

fn codex_claim_scope(fx: &Fixture, body: &Value) -> Vec<Value> {
    let claims = fx.active_claims();
    let claim = claims
        .iter()
        .find(|c| c["tool"].as_str().is_some_and(|t| t.starts_with("codex:")))
        .unwrap_or_else(|| panic!("auto-claim missing: {claims:#?}\n{body:#}"));
    claim["scope"].as_array().unwrap().clone()
}

/// Eight paths in one edit and a git directory the cache cannot be written to:
/// the edit runs ONE upstream lookup (counted, not timed), auto-claim covers
/// every path, and the warning arrives once. The hook deadline and the lookup
/// cap are lifted so machine load cannot turn the answer into a timeout; how
/// the hook behaves when the lookup is slow is the next test's job.
#[test]
#[cfg(debug_assertions)]
fn eight_path_edit_with_unwritable_cache_still_auto_claims() {
    use std::os::unix::fs::PermissionsExt as _;
    warm_up();
    let (fx, side) = behind_fixture("behind-eight");
    let git_dir = fx.repo.join(".git");
    let lookups = side.join("git-lookups.log");
    fs::set_permissions(&git_dir, fs::Permissions::from_mode(0o555)).unwrap();
    let out = fx.run_bin_stdin(
        &[
            "hook",
            "before-write",
            "--tool",
            "codex:eight",
            "--timeout-ms",
            "60000",
        ],
        &eight_path_envelope(),
        &[
            ("RALLY_SESSION_ID", "sess-eight"),
            ("RALLY_TEST_UPSTREAM_CAP_MS", "50000"),
            ("RALLY_TEST_UPSTREAM_GIT_LOG", lookups.to_str().unwrap()),
        ],
    );
    fs::set_permissions(&git_dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let body: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("not JSON: {e}: {}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(codex_claim_scope(&fx, &body).len(), 8, "every path claimed");
    let runs = fs::read_to_string(&lookups).unwrap_or_default();
    assert_eq!(runs.lines().count(), 1, "eight paths, one lookup: {runs}");
    assert!(!git_dir.join("rally-upstream-changes").exists());
    let context = body["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_else(|| panic!("no additionalContext: {body:#}"));
    assert!(
        context.contains("origin/main has 1 commit changing a.txt"),
        "{context}"
    );
    assert_eq!(context.matches("commit changing").count(), 1, "{context}");
}

/// The hook deadline the shell wrapper passes to the native hook by default
/// (`--timeout-ms "${RALLY_HOOK_TIMEOUT_MS:-3000}"` in rally-coordination-hook.sh).
const WRAPPER_DEFAULT_DEADLINE_MS: u64 = 3000;

/// The claim never waits on the drift lookup: with a `git log` that ignores
/// every budget and never returns, the hook still claims all eight paths and
/// answers well before its own deadline, only without the warning. A lookup
/// placed in front of the claim would block until the watchdog fires at the
/// deadline, so both the claim and the elapsed-time assertion catch it.
#[test]
#[cfg(debug_assertions)]
fn a_drift_lookup_that_never_finishes_cannot_cost_the_auto_claim() {
    warm_up();
    let (fx, side) = behind_fixture("behind-slow-git");
    let lookups = side.join("git-lookups.log");
    let deadline = WRAPPER_DEFAULT_DEADLINE_MS.to_string();
    let began = Instant::now();
    let out = fx.run_bin_stdin(
        &[
            "hook",
            "before-write",
            "--tool",
            "codex:slow",
            "--timeout-ms",
            &deadline,
        ],
        &eight_path_envelope(),
        &[
            ("RALLY_SESSION_ID", "sess-slow"),
            ("RALLY_TEST_UPSTREAM_GIT_DELAY_MS", "600000"),
            ("RALLY_TEST_UPSTREAM_GIT_LOG", lookups.to_str().unwrap()),
        ],
    );
    let elapsed = began.elapsed();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("did not complete"), "{stdout}");
    assert!(
        elapsed < Duration::from_millis(WRAPPER_DEFAULT_DEADLINE_MS),
        "the hook waited on the lookup until its deadline: {elapsed:?}"
    );
    let body: Value = serde_json::from_str(stdout.trim_end())
        .unwrap_or_else(|e| panic!("not JSON: {e}: {stdout}"));
    assert_eq!(codex_claim_scope(&fx, &body).len(), 8, "every path claimed");
    assert_eq!(
        fs::read_to_string(&lookups)
            .unwrap_or_default()
            .lines()
            .count(),
        1
    );
    assert!(!stdout.contains("commit changing"), "{stdout}");
}

/// The lookup's child process never outlives the hook: when the hook aborts
/// early while a slow `git log` stand-in is still running, the child is killed
/// before the hook exits instead of being orphaned.
#[test]
#[cfg(debug_assertions)]
fn an_early_abort_leaves_no_lookup_child_running() {
    warm_up();
    let (fx, side) = behind_fixture("behind-abort-child");
    let pids = side.join("child-pids.log");
    let stand_in = side.join("slow-git");
    write_executable(
        &stand_in,
        &format!(
            "#!/bin/sh\necho $$ >> '{}'\nexec sleep 30\n",
            pids.display()
        ),
    );
    let out = fx.run_bin_stdin(
        &["hook", "before-write", "--tool", "codex:abort"],
        &eight_path_envelope(),
        &[
            ("RALLY_SESSION_ID", "sess-abort"),
            ("RALLY_TEST_UPSTREAM_GIT_BIN", stand_in.to_str().unwrap()),
            ("RALLY_TEST_UPSTREAM_CAP_MS", "60000"),
            // Give the lookup time to start its child, then force the claim
            // stage's budget check to abort the transaction.
            ("RALLY_TEST_HOOK_STAGE_BLOCK_MS", "1500"),
            ("RALLY_TEST_HOOK_FORCE_DEADLINE", "1"),
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("UNCLAIMED"),
        "the forced abort must fire: {stdout}"
    );
    let recorded = fs::read_to_string(&pids).unwrap_or_default();
    let pid = recorded
        .lines()
        .next()
        .unwrap_or_else(|| panic!("the stand-in never started; the test proved nothing"))
        .trim()
        .to_string();
    let alive = Command::new("kill")
        .args(["-0", &pid])
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if alive {
        let _ = Command::new("kill").arg(&pid).status();
    }
    assert!(!alive, "lookup child {pid} outlived the hook");
}

#[test]
fn behind_upstream_warning_reaches_claude_through_the_hook_and_never_denies() {
    warm_up();
    for strict in [false, true] {
        let (fx, _side) = behind_fixture(if strict {
            "behind-strict"
        } else {
            "behind-advisory"
        });

        let stdin = json!({"tool_name":"Edit","tool_input":{"file_path":"a.txt"}}).to_string();
        let out = fx.run_shell(
            "before-write",
            "claude_code",
            &stdin,
            &[
                ("RALLY_BIN", BIN),
                ("RALLY_SESSION_ID", "sess-behind"),
                ("RALLY_HOOK_STRICT", if strict { "1" } else { "0" }),
                ("RALLY_HOOK_MS_BUDGET_SCALE", "4"),
                // What the warning says and where it lands is under test,
                // not how fast: lift the hook deadline and the lookup cap.
                ("RALLY_HOOK_TIMEOUT_MS", "60000"),
                ("RALLY_TEST_UPSTREAM_CAP_MS", "50000"),
            ],
        );
        assert!(
            out.status.success(),
            "exit {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let body: Value = serde_json::from_str(stdout.trim_end())
            .unwrap_or_else(|e| panic!("not JSON: {e}: {stdout}"));
        assert_eq!(
            body["hookSpecificOutput"]["permissionDecision"], "allow",
            "{body:#}"
        );
        let context = body["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_else(|| panic!("no additionalContext: {body:#}"));
        assert!(
            context.contains("origin/main has 1 commit changing"),
            "{context}"
        );
        assert!(
            context.contains("Pull or rebase before editing"),
            "{context}"
        );
        fx.cleanup();
    }
}

// ---------------------------------------------------------------------------
// Hook-created claims share the CLI's session identity
// ---------------------------------------------------------------------------

/// 2026-12-07 regression: a Claude Code session's before-write hook named its
/// claims `claude_code:<host-session>` from the envelope but stamped
/// `from_session_id` from env-only signals (the observer pid's
/// `sess:proc:...#live`). The same agent's CLI, with
/// `RALLY_SESSION_ID=<host-session>` exported, resolves
/// `sess:parent:<host-session>#live`, so its `say release` was refused with
/// "belongs to another claude_code:<host-session> session" -- naming its own
/// label. Both the native binary path and the legacy shell path must stamp the
/// envelope's session as the parent lease; a different session presenting the
/// same tool label must still be refused.
#[test]
fn hook_claims_are_releasable_by_the_same_session_and_refused_to_another() {
    warm_up();
    const HOST_SESSION: &str = "3f1c2a9e-5b7d-4e21-9c0a-7d6e5f4a3b21";
    const OTHER_SESSION: &str = "8a9b0c1d-2e3f-4a5b-8c7d-6e5f4a3b2c1d";
    let tool = format!("claude_code:{HOST_SESSION}");

    // `RALLY_NATIVE_HOOK=off` pins the shell's own `say claim` path.
    for (label, native) in [("native", true), ("shell", false)] {
        let fx = Fixture::new(&format!("hook-claim-identity-{label}"));
        let take_claim = |file: &str| -> String {
            let stdin = json!({
                "session_id": HOST_SESSION,
                "hook_event_name": "PreToolUse",
                "cwd": fx.repo.display().to_string(),
                "tool_name": "Write",
                "tool_input": {"file_path": fx.repo.join(file).display().to_string()},
            })
            .to_string();
            let mut envs = vec![("RALLY_BIN", BIN), ("RALLY_HOOK_MS_BUDGET_SCALE", "4")];
            if !native {
                envs.push(("RALLY_NATIVE_HOOK", "off"));
            }
            let out = fx.run_shell("before-write", "claude_code", &stdin, &envs);
            assert!(
                out.status.success(),
                "[{label}] hook failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let claims = fx.active_claims();
            let claim = claims
                .iter()
                .find(|c| {
                    c["tool"] == tool.as_str()
                        && c["scope"]
                            .as_array()
                            .is_some_and(|s| s.iter().any(|v| v == &json!(format!("file:{file}"))))
                })
                .unwrap_or_else(|| panic!("[{label}] no hook claim for {file} in {claims:#?}"));
            assert_eq!(
                claim["from_session_id"],
                json!(format!("sess:parent:{HOST_SESSION}#live")),
                "[{label}] hook claim must carry the host session's parent lease: {claim:#}"
            );
            claim["event_id"]
                .as_str()
                .expect("claim event_id")
                .to_string()
        };
        let release = |claim_id: &str, session: &str| {
            fx.run_bin_stdin(
                &[
                    "say",
                    "release",
                    "--tool",
                    &tool,
                    "--ref",
                    claim_id,
                    "--subject",
                    "done",
                    "--json",
                ],
                "",
                &[("RALLY_SESSION_ID", session)],
            )
        };

        // Different session, same tool label: refused, and the refusal names
        // both leases so the caller can see what did not match.
        let foreign = take_claim("src/foreign.rs");
        let refused = release(&foreign, OTHER_SESSION);
        assert!(
            !refused.status.success(),
            "[{label}] a different session must not release the claim"
        );
        // `--json` errors are reported on stdout; read both channels.
        let stderr = format!(
            "{}{}",
            String::from_utf8_lossy(&refused.stdout),
            String::from_utf8_lossy(&refused.stderr)
        );
        assert!(
            stderr.contains("belongs to another")
                && stderr.contains(&format!("sess:parent:{HOST_SESSION}#live"))
                && stderr.contains(&format!("sess:parent:{OTHER_SESSION}#live")),
            "[{label}] refusal must name owner and caller leases: {stderr}"
        );
        assert!(
            fx.active_claims()
                .iter()
                .any(|c| c["event_id"] == foreign.as_str()),
            "[{label}] refused claim must stay active"
        );

        // Same session (the agent exports its own host session id): allowed.
        let released = release(&foreign, HOST_SESSION);
        assert!(
            released.status.success(),
            "[{label}] same-session release of a hook claim failed: {}",
            String::from_utf8_lossy(&released.stderr)
        );
        assert!(
            !fx.active_claims()
                .iter()
                .any(|c| c["event_id"] == foreign.as_str()),
            "[{label}] released claim must leave the active set"
        );
        fx.cleanup();
    }
}
