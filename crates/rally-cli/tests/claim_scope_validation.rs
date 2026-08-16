// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Adversarial controls for claim-scope validation (persona-panel F4,
//! 2026-08-15).
//!
//! # The defect
//!
//! `ResourceScope::parse_claim_scope` returns `Option` and every caller
//! `filter_map`s it away, so a scope it cannot parse simply vanishes from
//! conflict detection. Measured on `56a6e39`, both of these committed
//! `ok: true`, exit 0, `append_outcomes[].warnings: []`:
//!
//! ```text
//! rally say claim --tool a:1 --subject s --scope garbage-scope --json
//! rally say claim --tool a:1 --subject s --json          # no --path/--scope
//! ```
//!
//! The resulting fact counts in `active_claims` and reads to every peer as
//! live coordination, while `conflicts_with` and `check before-write` cannot
//! see it. A claim that protects nothing is worse than no claim: a peer backs
//! off work that nothing is actually reserving.
//!
//! # What these controls convict
//!
//! Each arm performs the refused action and asserts REJECTION with exit 2 and
//! a durable-write count of zero. [`prose_kinds_keep_free_form_scopes`] is the
//! opposing control: the charter keeps non-claim kinds free, so a gate that
//! also caught `artifact`/`decision` would be over-broad, and only a test that
//! asserts the negative catches that.

use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

struct Workspace {
    cwd: PathBuf,
    home: PathBuf,
}

impl Workspace {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let cwd = std::env::temp_dir().join(format!("csv-{name}-{nanos}-cwd"));
        let home = std::env::temp_dir().join(format!("csv-{name}-{nanos}-home"));
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(cwd.join(".git")).unwrap();
        Self { cwd, home }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&self.cwd)
            .env("HOME", &self.home)
            .env("RALLY_HOOKS", "off")
            .args(args)
            .output()
            .unwrap()
    }

    /// Refusals are written to STDERR and successes to stdout, so a suite that
    /// asserts on rejection has to read both — reading stdout alone would make
    /// every refusal look like a crash.
    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let body = if out.stdout.is_empty() {
            &out.stderr
        } else {
            &out.stdout
        };
        serde_json::from_slice(body).unwrap_or_else(|e| {
            panic!(
                "cmd {:?} did not emit JSON ({e})\nstderr: {}\nstdout: {}",
                args,
                String::from_utf8_lossy(&out.stderr),
                String::from_utf8_lossy(&out.stdout),
            )
        })
    }

    /// How many facts the ledger holds. A refused command must not move this.
    fn max_seq(&self) -> u64 {
        let room = self.json(&["room", "--json"]);
        room["data"]["room"]["max_seq"].as_u64().unwrap_or(0)
    }

    fn cleanup(&self) {
        fs::remove_dir_all(&self.cwd).ok();
        fs::remove_dir_all(&self.home).ok();
    }
}

/// Assert a refusal: exit 2, `ok: false`, and a message that names the fix.
fn assert_refused(out: &Output, expect_in_message: &[&str]) {
    assert_eq!(
        out.status.code(),
        Some(2),
        "a claim that reserves nothing must exit 2 (usage), not commit.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let body: Value = serde_json::from_slice(&out.stderr)
        .unwrap_or_else(|e| panic!("refusal must be a JSON envelope on stderr ({e})"));
    assert_eq!(body["ok"], Value::Bool(false));
    assert_eq!(body["exit_code"], 2);
    let message = body["error"].as_str().expect("error must be a string");
    for needle in expect_in_message {
        assert!(
            message.contains(needle),
            "refusal must mention {needle:?} so the caller can act on it; got: {message}"
        );
    }
}

// ---------------------------------------------------------------------------
// Arm 1 — a scope with no known type prefix.
// ---------------------------------------------------------------------------

#[test]
fn claim_with_unknown_scope_type_is_refused() {
    let ws = Workspace::new("garbage");
    let before = ws.max_seq();
    let out = ws.run(&[
        "say",
        "claim",
        "--tool",
        "a:1",
        "--subject",
        "s",
        "--scope",
        "garbage-scope",
        "--json",
    ]);
    assert_refused(&out, &["garbage-scope", "cross-repo", "--path"]);
    assert_eq!(
        ws.max_seq(),
        before,
        "a refused claim must write nothing — not even the auto-registered \
         presence fact, which would make the room report an agent that never \
         successfully entered"
    );
    ws.cleanup();
}

/// The likelier field typo is a near-miss on a real type, not obvious garbage.
/// It must fail identically, or the gate only catches careless input.
#[test]
fn claim_with_near_miss_scope_type_is_refused() {
    let ws = Workspace::new("nearmiss");
    let out = ws.run(&[
        "say",
        "claim",
        "--tool",
        "a:1",
        "--subject",
        "s",
        "--scope",
        "files:src/lib.rs",
        "--json",
    ]);
    assert_refused(&out, &["files:src/lib.rs"]);
    ws.cleanup();
}

/// A bare path passed to `--scope` (no `file:` prefix) is the most common
/// real-world spelling of this mistake — this repo's own suite did it.
#[test]
fn claim_with_bare_path_as_scope_is_refused() {
    let ws = Workspace::new("barepath");
    let out = ws.run(&[
        "say",
        "claim",
        "--tool",
        "a:1",
        "--subject",
        "s",
        "--scope",
        "crates/rally-cli/src/lib.rs",
        "--json",
    ]);
    assert_refused(&out, &["crates/rally-cli/src/lib.rs", "--path"]);
    ws.cleanup();
}

/// A typo'd second scope must not ride in on a valid first one: the caller
/// believes both resources are reserved, and one silently is not.
#[test]
fn claim_mixing_a_valid_scope_with_junk_is_refused() {
    let ws = Workspace::new("mixed");
    let out = ws.run(&[
        "say",
        "claim",
        "--tool",
        "a:1",
        "--subject",
        "s",
        "--path",
        "src/lib.rs",
        "--scope",
        "garbage-scope",
        "--json",
    ]);
    assert_refused(&out, &["garbage-scope"]);
    ws.cleanup();
}

// ---------------------------------------------------------------------------
// Arm 2 — a claim with no scope at all.
// ---------------------------------------------------------------------------

#[test]
fn claim_with_no_scope_is_refused() {
    let ws = Workspace::new("empty");
    let before = ws.max_seq();
    let out = ws.run(&["say", "claim", "--tool", "a:1", "--subject", "s", "--json"]);
    assert_refused(&out, &["no resource scope", "--path"]);
    assert_eq!(ws.max_seq(), before, "a refused claim must write nothing");
    ws.cleanup();
}

/// Lineage markers record provenance, not ownership. A claim carrying only
/// `--run`/`--step` is the empty-scope defect wearing a prefix.
#[test]
fn claim_with_only_lineage_markers_is_refused() {
    let ws = Workspace::new("lineage");
    let out = ws.run(&[
        "say",
        "claim",
        "--tool",
        "a:1",
        "--subject",
        "s",
        "--run",
        "r1",
        "--step",
        "s1",
        "--json",
    ]);
    assert_refused(&out, &["no resource scope"]);
    ws.cleanup();
}

// ---------------------------------------------------------------------------
// Opposing controls — what must still work.
// ---------------------------------------------------------------------------

#[test]
fn path_scoped_claim_still_commits() {
    let ws = Workspace::new("valid-path");
    let body = ws.json(&[
        "say",
        "claim",
        "--tool",
        "a:1",
        "--subject",
        "s",
        "--path",
        "src/lib.rs",
        "--json",
    ]);
    assert_eq!(body["ok"], Value::Bool(true), "got: {body}");
    let scope = body["data"]["say"]["fact"]["scope"].as_array().unwrap();
    assert!(
        scope.iter().any(|s| s == "file:src/lib.rs"),
        "claim must carry the normalized file scope; got: {scope:?}"
    );
    ws.cleanup();
}

/// Every resource type the README documents must survive the gate, or the gate
/// is narrower than the documented vocabulary.
#[test]
fn every_documented_resource_type_is_claimable() {
    let ws = Workspace::new("all-types");
    for scope in [
        "workspace:main",
        "repo:agent-rally-point",
        "file:src/lib.rs",
        "dir:crates",
        "branch:main",
        "commit:abc123",
        "port:8080",
        "process:1234",
        "service:postgres-dev",
        "task:t-1",
        "cross-repo:a+b",
    ] {
        let out = ws.run(&[
            "say",
            "claim",
            "--tool",
            "a:1",
            "--subject",
            scope,
            "--scope",
            scope,
            "--json",
        ]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "documented resource type must be claimable: {scope}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr),
        );
    }
    ws.cleanup();
}

/// A path-scoped claim stamped with the run/step it belongs to is the normal
/// workstream shape — the markers must not be mistaken for junk.
#[test]
fn lineage_markers_ride_along_with_a_real_resource() {
    let ws = Workspace::new("lineage-ok");
    let body = ws.json(&[
        "say",
        "claim",
        "--tool",
        "a:1",
        "--subject",
        "s",
        "--path",
        "src/lib.rs",
        "--run",
        "r1",
        "--step",
        "s1",
        "--json",
    ]);
    assert_eq!(body["ok"], Value::Bool(true), "got: {body}");
    ws.cleanup();
}

/// The charter keeps prose kinds free: they describe rather than reserve, so
/// an unparseable scope on one costs nothing and must not be refused.
#[test]
fn prose_kinds_keep_free_form_scopes() {
    let ws = Workspace::new("prose");
    for kind in ["artifact", "decision", "risk", "lesson", "blocker"] {
        let out = ws.run(&[
            "say",
            kind,
            "--tool",
            "p:1",
            "--subject",
            &format!("prose {kind}"),
            "--scope",
            "garbage-scope",
            "--json",
        ]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "prose kind {kind} must keep free-form scopes (charter); stderr: {}",
            String::from_utf8_lossy(&out.stderr),
        );
    }
    ws.cleanup();
}
