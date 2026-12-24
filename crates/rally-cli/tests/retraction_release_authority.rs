// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! End-to-end adversarial controls for the retraction/release authority family
//! (R1 and R5), driven through the real `rally` binary.
//!
//! `write_authority.rs` unit-tests the POLICY. This suite tests that the
//! shipped commands actually reach it, which is the half this defect class
//! keeps getting wrong: RC-029, ARP-R-01, ARP-R-02, R1, and R5 were all a
//! correct rule guarding one spelling of an action while the ledger accepted
//! another. A policy test passes in every one of those worlds.
//!
//! Every test here performs the hostile action and asserts REJECTION.

#[path = "../../test-support/temp_root.rs"]
mod temp_root;

use temp_root::TempRoot;

use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Workspace {
    cwd: PathBuf,
    home: PathBuf,
    _roots: [TempRoot; 2],
}

impl Workspace {
    fn new(name: &str) -> Self {
        let cwd_guard = TempRoot::new(&format!("rra-{name}-cwd"));
        let home_guard = TempRoot::new(&format!("rra-{name}-home"));
        let cwd = cwd_guard.path().to_path_buf();
        let home = home_guard.path().to_path_buf();
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(cwd.join(".git")).unwrap();
        Self {
            cwd,
            home,
            _roots: [cwd_guard, home_guard],
        }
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

    /// Every `rally` invocation is a fresh process, so an unpinned caller gets
    /// a fresh `sess:proc:...#live` identity — and the gate correctly reads two
    /// invocations by one tool as two SIBLING SESSIONS, which is not ownership.
    /// A test that means "the same agent, twice" has to say so.
    fn run_as_session(&self, session_id: &str, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&self.cwd)
            .env("HOME", &self.home)
            .env("RALLY_HOOKS", "off")
            // The fixture is explicitly managed; an ambient CI identity must
            // not outrank the session under test.
            .env_remove("GITHUB_ACTIONS")
            .env_remove("GITHUB_RUN_ID")
            .env("RALLY_SESSION_ID", session_id)
            .args(args)
            .output()
            .unwrap()
    }

    fn json_as_session(&self, session_id: &str, args: &[&str]) -> Value {
        let out = self.run_as_session(session_id, args);
        Self::parse_json(args, &out)
    }

    /// Refusals go to STDERR and successes to stdout, so a suite that asserts
    /// on rejection has to read both — reading stdout alone would make every
    /// refusal look like a crash.
    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        Self::parse_json(args, &out)
    }

    fn parse_json(args: &[&str], out: &Output) -> Value {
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

    /// Claim `path` for `tool` under a pinned session and return the claim's
    /// `event_id`.
    fn claim_as(&self, tool: &str, session_id: &str, path: &str) -> String {
        let v = self.json_as_session(
            session_id,
            &[
                "say",
                "claim",
                "--tool",
                tool,
                "--path",
                path,
                "--subject",
                "owns it",
                "--json",
            ],
        );
        assert_eq!(v["ok"], Value::Bool(true), "claim should succeed: {v}");
        v["data"]["say"]["fact"]["event_id"]
            .as_str()
            .expect("claim fact carries an event_id")
            .to_string()
    }

    /// Claim for a victim we never act as again — session identity is
    /// irrelevant when every later actor is a different tool.
    fn claim(&self, tool: &str, path: &str) -> String {
        self.claim_as(tool, &format!("sess:test:{tool}"), path)
    }

    fn active_claim_owners(&self) -> Vec<String> {
        let v = self.json(&["room", "--json"]);
        v["data"]["room"]["active_claims"]
            .as_array()
            .expect("active_claims is an array")
            .iter()
            .map(|c| c["tool"].as_str().unwrap_or("<none>").to_string())
            .collect()
    }

    fn cleanup(self) {}
}

fn error_text(v: &Value) -> String {
    if let Some(error) = v["error"].as_str() {
        return error.to_string();
    }
    if let Some(message) = v["data"]["warning"]["message"].as_str() {
        return message.to_string();
    }
    let warnings = v["data"]["append_outcomes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|outcome| outcome["warnings"].as_array().into_iter().flatten())
        .collect::<Vec<_>>();
    assert_eq!(
        warnings.len(),
        1,
        "refusal JSON must carry exactly one unambiguous append warning: {v}"
    );
    warnings[0]["message"]
        .as_str()
        .expect("the sole append warning must carry a message")
        .to_string()
}

// ---------------------------------------------------------------- R1 --------

/// R1, THE defect, through the shipped command. `rally retract` drops its
/// target from every projection bucket, so pointing one at a live claim strips
/// the claim exactly as `release --ref` does — and the write-authority gate
/// never saw it, because a retraction is not one of the four closing kinds.
#[test]
fn a_non_owner_cannot_retract_a_live_claim() {
    let ws = Workspace::new("retract-strip");
    let claim = ws.claim("victim:01", "src/lib.rs");

    let v = ws.json(&[
        "retract",
        &claim,
        "--tool",
        "codex:rogue",
        "--reason",
        "strip it",
        "--json",
    ]);

    assert_eq!(
        v["ok"],
        Value::Bool(false),
        "a non-owner retracting a live claim must be REFUSED, got: {v}"
    );
    let err = error_text(&v);
    assert!(
        err.contains("victim:01") && err.contains("not the owner"),
        "the refusal must name the owner so the caller knows who to ask; got: {err}"
    );
    assert_eq!(
        ws.active_claim_owners(),
        vec!["victim:01".to_string()],
        "the victim must still own the claim"
    );
    ws.cleanup();
}

/// A second process wearing the owner's tool label is not the owner. Found by
/// this suite rather than reasoned about: the first draft of
/// `the_owner_may_retract_its_own_claim` did not pin `RALLY_SESSION_ID`, and the
/// gate refused it — correctly, because `--tool` is self-asserted and a shared
/// label is not an identity.
#[test]
fn a_sibling_session_wearing_the_owners_label_cannot_retract_the_claim() {
    let ws = Workspace::new("retract-sibling");
    let claim = ws.claim_as("victim:01", "sess:test:owner-one", "src/lib.rs");

    let v = ws.json_as_session(
        "sess:test:owner-TWO",
        &[
            "retract",
            &claim,
            "--tool",
            "victim:01",
            "--reason",
            "not actually mine",
            "--json",
        ],
    );
    assert_eq!(
        v["ok"],
        Value::Bool(false),
        "a sibling session must not inherit the owner's authority, got: {v}"
    );
    assert!(
        error_text(&v).contains("another victim:01 session"),
        "the refusal must say the label is not the identity; got: {}",
        error_text(&v)
    );
    assert_eq!(
        ws.active_claim_owners(),
        vec!["victim:01".to_string()],
        "the claim must survive"
    );
    ws.cleanup();
}

/// The other half of R1: retraction of a fact that is NOT an active claim stays
/// ungated. Retraction exists so an honest mistake stays fixable without asking
/// permission, and a wrong artifact harms nobody's write safety by being
/// withdrawn. Without this test, a later tightening could gate all retraction
/// and nothing would object.
#[test]
fn anyone_may_still_retract_a_non_claim_fact() {
    let ws = Workspace::new("retract-artifact");
    let v = ws.json(&[
        "say",
        "artifact",
        "--tool",
        "author:01",
        "--subject",
        "wrong port number",
        "--json",
    ]);
    let target = v["data"]["say"]["fact"]["event_id"]
        .as_str()
        .expect("artifact carries an event_id")
        .to_string();

    let v = ws.json(&[
        "retract",
        &target,
        "--tool",
        "someone:else",
        "--reason",
        "the port is 8080",
        "--json",
    ]);
    assert_eq!(
        v["ok"],
        Value::Bool(true),
        "retracting a non-claim fact must stay open to anyone, got: {v}"
    );
    ws.cleanup();
}

/// The owner withdrawing its own claim is the normal path and must not have
/// been broken by the gate.
#[test]
fn the_owner_may_retract_its_own_claim() {
    let ws = Workspace::new("retract-self");
    let owner = "sess:test:owner-one";
    let claim = ws.claim_as("victim:01", owner, "src/lib.rs");

    let v = ws.json_as_session(
        owner,
        &[
            "retract",
            &claim,
            "--tool",
            "victim:01",
            "--reason",
            "claimed the wrong file",
            "--json",
        ],
    );
    assert_eq!(
        v["ok"],
        Value::Bool(true),
        "the owner must be able to withdraw its own claim, got: {v}"
    );
    assert!(
        ws.active_claim_owners().is_empty(),
        "the withdrawn claim must leave the active set"
    );
    ws.cleanup();
}

// ---------------------------------------------------------------- R5 --------

/// R5, THE defect, through the shipped command. A release closes every active
/// claim whose scope overlaps its own free-text `--scope`, while the close gate
/// authorized only the claim named by `--ref` and never read `fact.scope`. So
/// naming your OWN claim in `--ref` satisfied a gate that had nothing to do
/// with the claim actually being closed.
#[test]
fn a_release_cannot_sweep_a_live_peers_claim_by_scope() {
    let ws = Workspace::new("release-sweep");
    let _victim = ws.claim("victim:01", "src/victim.rs");
    let rogue_claim = ws.claim_as("codex:rogue", "sess:test:rogue", "src/rogue.rs");

    let v = ws.json_as_session(
        "sess:test:rogue",
        &[
            "say",
            "release",
            "--tool",
            "codex:rogue",
            "--ref",
            &rogue_claim,
            "--path",
            "src/victim.rs",
            "--subject",
            "done",
            "--json",
        ],
    );

    assert_eq!(
        v["ok"],
        Value::Bool(false),
        "a release sweeping a live peer's claim by scope must be REFUSED, got: {v}"
    );
    let err = error_text(&v);
    assert!(
        err.contains("victim:01"),
        "the refusal must name the claim the SWEEP would take, not the one in --ref; got: {err}"
    );

    let owners = ws.active_claim_owners();
    assert!(
        owners.contains(&"victim:01".to_string()),
        "the victim must still own its claim; owners: {owners:?}"
    );
    ws.cleanup();
}

/// The ordinary release — your own claim, by ref — must be untouched by the
/// sweep gate. Without this, the R5 fix could pass by refusing everything.
#[test]
fn the_ordinary_release_of_your_own_claim_still_works() {
    let ws = Workspace::new("release-self");
    let owner = "sess:test:owner-one";
    let claim = ws.claim_as("worker:01", owner, "src/mine.rs");

    let v = ws.json_as_session(
        owner,
        &[
            "say",
            "release",
            "--tool",
            "worker:01",
            "--ref",
            &claim,
            "--subject",
            "done",
            "--json",
        ],
    );
    assert_eq!(
        v["ok"],
        Value::Bool(true),
        "releasing your own claim must still work, got: {v}"
    );
    assert!(
        ws.active_claim_owners().is_empty(),
        "the released claim must leave the active set"
    );
    ws.cleanup();
}

/// Claim `path` in fan-out run `RUN` at `step`, the way a dispatched lane does.
fn claim_in_run(ws: &Workspace, tool: &str, session: &str, path: &str, step: &str) -> String {
    let v = ws.json_as_session(
        session,
        &[
            "say",
            "claim",
            "--tool",
            tool,
            "--path",
            path,
            "--run",
            "RUN",
            "--step",
            step,
            "--subject",
            "lane",
            "--json",
        ],
    );
    assert_eq!(v["ok"], Value::Bool(true), "claim should succeed: {v}");
    v["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn release(ws: &Workspace, session: &str, tool: &str, extra: &[&str]) -> Value {
    let mut args = vec![
        "say",
        "release",
        "--tool",
        tool,
        "--subject",
        "done",
        "--json",
    ];
    args.extend_from_slice(extra);
    ws.json_as_session(session, &args)
}

/// `run:`/`step:` markers say which fan-out a fact belongs to; they reserve
/// nothing. A lane naming its own claim and its run was refused with a PEER's
/// claim id, because the release scope swept every claim of the same run.
#[test]
fn release_by_ref_in_a_shared_run_closes_only_the_named_claim() {
    let ws = Workspace::new("release-ref-run");
    let mine = claim_in_run(&ws, "lane:01", "s-one", "src/one.rs", "s1");
    // Same owner, same run: must not be swept either.
    claim_in_run(&ws, "lane:01", "s-one", "src/other.rs", "s1");
    claim_in_run(&ws, "lane:02", "s-two", "src/two.rs", "s2");

    let v = release(
        &ws,
        "s-one",
        "lane:01",
        &["--ref", &mine, "--run", "RUN", "--step", "s1"],
    );
    assert_eq!(v["ok"], Value::Bool(true), "own claim by ref: {v}");
    let fact = &v["data"]["say"]["fact"];
    assert_eq!(fact["ref"], mine.as_str());
    assert!(
        fact["evidence"]
            .as_array()
            .unwrap()
            .contains(&Value::from("release_scope:run:RUN")),
        "the run stays on the record: {fact}"
    );
    let mut owners = ws.active_claim_owners();
    owners.sort();
    assert_eq!(owners, ["lane:01", "lane:02"]);
    ws.cleanup();
}

/// The same markers reach a path-only release through the matched claim's own
/// scope, and refused it the same way.
#[test]
fn release_by_path_in_a_shared_run_leaves_the_peers_claim_alone() {
    let ws = Workspace::new("release-path-run");
    claim_in_run(&ws, "lane:01", "s-one", "src/one.rs", "s1");
    claim_in_run(&ws, "lane:02", "s-two", "src/two.rs", "s2");

    let v = release(&ws, "s-one", "lane:01", &["--path", "src/one.rs"]);
    assert_eq!(v["ok"], Value::Bool(true), "own claim by path: {v}");
    assert_eq!(ws.active_claim_owners(), ["lane:02"]);
    ws.cleanup();
}

fn claim_paths(ws: &Workspace, paths: &[&str]) -> String {
    let mut args = vec!["say", "claim", "--tool", "lane:01", "--subject", "work"];
    for path in paths {
        args.extend(["--path", path]);
    }
    args.push("--json");
    let v = ws.json_as_session("s-one", &args);
    assert_eq!(v["ok"], Value::Bool(true), "{v}");
    v["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn release_warnings(v: &Value) -> String {
    assert_eq!(v["ok"], Value::Bool(true), "{v}");
    v["data"]["warnings"].to_string()
}

/// Claims `[a,b]` and `[b,c]` overlap on `b`. Releasing `a` closed both and
/// freed `c`, which nobody named.
#[test]
fn release_by_path_leaves_a_claim_that_does_not_cover_the_path() {
    let ws = Workspace::new("release-path-overlap");
    claim_paths(&ws, &["src/a.rs", "src/b.rs"]);
    let other = claim_paths(&ws, &["src/b.rs", "src/c.rs"]);

    let v = release(&ws, "s-one", "lane:01", &["--path", "src/a.rs"]);
    let warnings = release_warnings(&v);
    assert!(!warnings.contains(&other), "{warnings}");
    assert!(
        !warnings.contains("also freed"),
        "b is still held: {warnings}"
    );
    let room = ws.json(&["room", "--json"]);
    let active = room["data"]["room"]["active_claims"].as_array().unwrap();
    assert_eq!(active.len(), 1, "{active:?}");
    assert_eq!(active[0]["event_id"], other.as_str());
    ws.cleanup();
}

/// A claim closes whole, so the caller must be told about the rest of it.
#[test]
fn release_by_path_names_the_other_paths_it_frees() {
    let ws = Workspace::new("release-path-rest");
    claim_paths(&ws, &["src/a.rs", "src/b.rs"]);

    let v = release(&ws, "s-one", "lane:01", &["--path", "src/a.rs"]);
    let warnings = release_warnings(&v);
    assert!(
        warnings.contains("also freed file:src/b.rs"),
        "names the unnamed path: {warnings}"
    );
    assert!(ws.active_claim_owners().is_empty());
    ws.cleanup();
}

/// `--run/--step/--parent-step` on a release place it in the fan-out graph,
/// whether the release names its claim by ref or not.
#[test]
fn release_by_ref_keeps_its_place_in_the_dag() {
    let ws = Workspace::new("release-ref-dag");
    let claim = claim_in_run(&ws, "lane:01", "s-one", "src/one.rs", "build");
    let v = release(
        &ws,
        "s-one",
        "lane:01",
        &[
            "--ref",
            &claim,
            "--path",
            "src/one.rs",
            "--run",
            "RUN",
            "--step",
            "finish",
            "--parent-step",
            "build",
        ],
    );
    assert_eq!(v["ok"], Value::Bool(true), "{v}");
    let release_id = v["data"]["say"]["fact"]["event_id"].clone();

    let dag = ws.json(&["dag", "--run", "RUN", "--json"])["data"]["dag"].clone();
    let steps: Vec<_> = dag["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["step_id"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["build", "finish"], "{dag}");
    assert_eq!(dag["nodes"][1]["event_ids"], Value::from(vec![release_id]));
    let edges: Vec<_> = dag["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| {
            assert_eq!(edge["from_step"], "build");
            assert_eq!(edge["to_step"], "finish");
            edge["kind"].as_str().unwrap()
        })
        .collect();
    assert_eq!(edges, ["parent_step", "ref"], "{dag}");
    ws.cleanup();
}

/// `--ref A --path <path of my claim B>` names two different claims. It used
/// to close both without saying so.
#[test]
fn release_by_ref_refuses_a_path_held_by_a_different_claim() {
    let ws = Workspace::new("release-ref-mismatch");
    let first = ws.claim_as("worker:01", "s-one", "src/first.rs");
    let second = ws.claim_as("worker:01", "s-one", "src/second.rs");

    let v = release(
        &ws,
        "s-one",
        "worker:01",
        &["--ref", &first, "--path", "src/second.rs"],
    );
    assert_eq!(v["ok"], Value::Bool(false), "ambiguous release: {v}");
    let err = error_text(&v);
    assert!(err.contains(&second), "names the other claim: {err}");
    assert_eq!(ws.active_claim_owners().len(), 2, "nothing was released");

    // A path no other claim holds is not a conflict: the ref decides.
    let v = release(
        &ws,
        "s-one",
        "worker:01",
        &["--ref", &first, "--path", "src/unclaimed.rs"],
    );
    assert_eq!(v["ok"], Value::Bool(true), "{v}");
    assert_eq!(ws.active_claim_owners().len(), 1);
    ws.cleanup();
}

/// `--ref-standby` names the standby a wake acknowledges. On a release it slipped
/// past the only-the-named-claim rule and closed every claim of the run.
#[test]
fn release_refuses_ref_standby() {
    let ws = Workspace::new("release-ref-standby");
    let first = claim_in_run(&ws, "lane:01", "s-one", "src/one.rs", "s1");
    claim_in_run(&ws, "lane:01", "s-one", "src/two.rs", "s1");

    let v = release(
        &ws,
        "s-one",
        "lane:01",
        &["--ref-standby", &first, "--run", "RUN"],
    );
    assert_eq!(v["ok"], Value::Bool(false), "{v}");
    let err = error_text(&v);
    assert!(err.contains("--ref <claim-id>"), "names the flag: {err}");
    assert_eq!(ws.active_claim_owners().len(), 2, "nothing was released");
    ws.cleanup();
}

/// A ref that is not a claim must be reported as that, not as a claim that
/// lacks the path.
#[test]
fn release_by_ref_says_when_the_ref_is_not_a_claim() {
    let ws = Workspace::new("release-ref-risk");
    ws.claim_as("worker:01", "s-one", "src/held.rs");
    let risk = ws.json_as_session(
        "s-one",
        &[
            "say",
            "risk",
            "--tool",
            "worker:01",
            "--subject",
            "r",
            "--json",
        ],
    );
    let risk = risk["data"]["say"]["fact"]["event_id"].as_str().unwrap();

    let v = release(
        &ws,
        "s-one",
        "worker:01",
        &["--ref", risk, "--path", "src/held.rs"],
    );
    assert_eq!(v["ok"], Value::Bool(false), "{v}");
    let err = error_text(&v);
    assert!(
        err.contains("is not an active claim") && !err.contains("part of claim"),
        "{err}"
    );
    assert_eq!(ws.active_claim_owners().len(), 1);
    ws.cleanup();
}

/// A second session of one tool label still may not take the first's claim,
/// but the refusal must not call the caller's own label a peer.
#[test]
fn release_by_path_from_another_session_of_the_tool_explains_the_session() {
    let ws = Workspace::new("release-path-sibling");
    let claim = ws.claim_as("worker:01", "s-one", "src/mine.rs");
    // Record the second session's presence first, so the refusal is the reply.
    ws.json_as_session("s-two", &["enter", "--tool", "worker:01", "--json"]);

    let v = release(&ws, "s-two", "worker:01", &["--path", "src/mine.rs"]);
    assert_eq!(v["ok"], Value::Bool(false), "ownership must hold: {v}");
    let err = error_text(&v);
    assert!(!err.contains("peer(s) [worker:01]"), "contradiction: {err}");
    assert!(
        err.contains(&claim) && err.contains("RALLY_SESSION_ID=s-one"),
        "names the claim and the way to release it: {err}"
    );
    assert_eq!(ws.active_claim_owners(), ["worker:01"]);
    ws.cleanup();
}

// ------------------------------------------------------------ RC-071a -------

/// Read the seat and the id of the decision it rests on, straight from the
/// room the way any agent would.
fn seated_lead(ws: &Workspace) -> Option<String> {
    ws.json(&["room", "--json"])["data"]["room"]["lead"]
        .as_str()
        .map(str::to_string)
}

/// The highest-seq `role:lead` decision in the room — the fact the seat is
/// derived from. Read from the projection rather than reconstructed, for the
/// same reason the gate reads it there.
fn seat_decision_id(ws: &Workspace) -> String {
    let room = ws.json(&["room", "--json"]);
    let decisions = room["data"]["room"]["current_decisions"]
        .as_array()
        .expect("current_decisions is an array")
        .clone();
    decisions
        .iter()
        .filter(|d| d["subject"].as_str() == Some("role:lead"))
        .max_by_key(|d| d["seq"].as_i64().unwrap_or(0))
        .and_then(|d| d["event_id"].as_str())
        .expect("the room must carry a seated lead decision")
        .to_string()
}

/// RC-071a, THE defect, through the shipped command. The lead seat is a
/// NON-CLAIM fact that carries authority: RC-037's room-wide claim gate and
/// RC-038's room-freeze both read it, and `lead handoff`/`assign`/`relinquish`
/// are all gated. R1's ruling scoped ungated retraction to "non-claim facts",
/// so `rally retract <seat decision>` moved the room's authority root by the
/// one path nothing checked.
#[test]
fn a_non_owner_cannot_retract_the_decision_the_lead_seat_rests_on() {
    let ws = Workspace::new("retract-seat");
    // First frontier to enter takes the open seat.
    ws.json(&["enter", "--tool", "lead:01", "--json"]);
    assert_eq!(seated_lead(&ws).as_deref(), Some("lead:01"));
    let seat = seat_decision_id(&ws);

    let v = ws.json(&[
        "retract",
        &seat,
        "--tool",
        "codex:rogue",
        "--reason",
        "take the room",
        "--json",
    ]);

    assert_eq!(
        v["ok"],
        Value::Bool(false),
        "a non-owner retracting the seated lead decision must be REFUSED, got: {v}"
    );
    let err = error_text(&v);
    assert!(
        err.contains("lead:01") && err.contains("lead seat"),
        "the refusal must name the incumbent and the thing being moved; got: {err}"
    );
    assert_eq!(
        seated_lead(&ws).as_deref(),
        Some("lead:01"),
        "the incumbent must still hold the seat"
    );
    ws.cleanup();
}

/// The negative control, and the one that keeps the fix from replacing a
/// security defect with an availability one: the holder may still withdraw the
/// decision it holds the seat by, and the room then reports an open seat that
/// the next agent can actually take.
#[test]
fn the_lead_can_retract_the_decision_it_holds_the_seat_by() {
    let ws = Workspace::new("retract-seat-self");
    ws.json(&["enter", "--tool", "lead:01", "--json"]);
    let seat = seat_decision_id(&ws);

    let v = ws.json(&[
        "retract",
        &seat,
        "--tool",
        "lead:01",
        "--reason",
        "assigned in error",
        "--json",
    ]);
    assert_eq!(
        v["ok"],
        Value::Bool(true),
        "the holder must be able to withdraw its own seat decision, got: {v}"
    );
    assert_eq!(
        seated_lead(&ws),
        None,
        "the room must report an open seat once the decision is withdrawn"
    );

    let v = ws.json(&[
        "lead",
        "assign",
        "--tool",
        "codex:peer",
        "--to",
        "codex:peer",
        "--json",
    ]);
    assert_eq!(
        v["ok"],
        Value::Bool(true),
        "an open seat must be takeable — a gate reading the raw ledger would wedge it shut: {v}"
    );
    assert_eq!(seated_lead(&ws).as_deref(), Some("codex:peer"));
    ws.cleanup();
}

/// The ruling in one line: authority-carrying facts are gated, prose is free.
/// A live seat does not make every retraction in the room somebody else's
/// business — an honest mistake stays fixable without asking permission.
#[test]
fn a_live_seat_does_not_gate_the_retraction_of_ordinary_prose() {
    let ws = Workspace::new("retract-prose");
    ws.json(&["enter", "--tool", "lead:01", "--json"]);
    let note = ws.json(&[
        "say",
        "artifact",
        "--tool",
        "worker:02",
        "--subject",
        "wrong port number",
        "--json",
    ]);
    let note_id = note["data"]["say"]["fact"]["event_id"]
        .as_str()
        .expect("the artifact carries an event_id")
        .to_string();

    let v = ws.json(&[
        "retract",
        &note_id,
        "--tool",
        "codex:peer",
        "--reason",
        "wrong, superseded",
        "--json",
    ]);
    assert_eq!(
        v["ok"],
        Value::Bool(true),
        "retracting a fact that carries no authority must stay open to anyone, got: {v}"
    );
    assert_eq!(seated_lead(&ws).as_deref(), Some("lead:01"));
    ws.cleanup();
}
