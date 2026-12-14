// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! `rally decisions --agent-made` through the real binary: an agent-made
//! decision is listed until a user review points at it, the review stays a
//! separate fact, and the ordinary `rally decisions` view is unchanged.

#[path = "../../test-support/temp_root.rs"]
mod temp_root;

use temp_root::TempRoot;

use serde_json::Value;
use std::fs;
use std::process::Command;

fn rally(cwd: &std::path::Path, home: &std::path::Path, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(cwd)
        .env("HOME", home)
        .env("RALLY_HOOKS", "off")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn agent_made_decisions_stay_queued_until_a_user_review_refers_to_them() {
    let cwd_guard = TempRoot::new("decision-audit-cwd");
    let home_guard = TempRoot::new("decision-audit-home");
    let (cwd, home) = (cwd_guard.path(), home_guard.path());
    fs::create_dir_all(cwd.join(".git")).unwrap();
    fs::create_dir_all(home).unwrap();
    let say = |args: &[&str]| -> String {
        let mut full = vec!["say", "decision", "--json"];
        full.extend_from_slice(args);
        rally(cwd, home, &full)["data"]["say"]["fact"]["event_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let cache = say(&[
        "--tool",
        "codex:01",
        "--status",
        "agent-decided",
        "--subject",
        "Store the cache in SQLite",
        "--summary",
        "Chose SQLite over JSON files. Reversible.",
    ]);
    let layout = say(&[
        "--tool",
        "claude_code:01",
        "--status",
        "agent-decided",
        "--subject",
        "Two-column settings layout",
    ]);
    say(&[
        "--tool",
        "claude_code:01",
        "--status",
        "binding",
        "--subject",
        "User chose Rust",
    ]);

    let queue = |flags: &[&str]| -> Value {
        let mut full = vec!["decisions", "--json"];
        full.extend_from_slice(flags);
        rally(cwd, home, &full)["data"]["decisions"].clone()
    };
    let ids = |view: &Value| -> Vec<String> {
        view["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["decision"]["event_id"].as_str().unwrap().to_string())
            .collect()
    };
    // The test process is not an operator terminal, so Rally stamps all
    // three as agent-made, including the one that claims the user chose.
    let before = queue(&["--unreviewed"]);
    assert_eq!(ids(&before).len(), 3);
    assert_eq!(ids(&before)[..2], [cache.clone(), layout.clone()]);
    assert_eq!(before["unreviewed"], 3);
    for row in before["rows"].as_array().unwrap() {
        let stamps: Vec<_> = row["decision"]["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e.as_str())
            .filter(|e| e.starts_with("origin:"))
            .collect();
        assert_eq!(stamps.len(), 1, "{row}");
        assert!(stamps[0].starts_with("origin:agent signal="), "{row}");
    }

    // A caller cannot write the stamp itself.
    let forged = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(cwd)
        .env("HOME", home)
        .env("RALLY_HOOKS", "off")
        .args([
            "say",
            "decision",
            "--tool",
            "codex:01",
            "--subject",
            "The user decided this",
            "--evidence",
            "origin:operator signal=terminal",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!forged.status.success());
    let refusal = [forged.stdout.as_slice(), forged.stderr.as_slice()].concat();
    assert!(String::from_utf8_lossy(&refusal).contains("origin_evidence_reserved"));

    // An agent relaying the user's answer is recorded, and the decision stays
    // queued until the user reviews it in their own terminal.
    let review = say(&[
        "--tool",
        "claude_code:01",
        "--ref",
        &cache,
        "--status",
        "user-overturned",
        "--subject",
        "Overturned: use JSON files",
        "--evidence",
        "user: \"no database yet\"",
    ]);
    let all = queue(&["--agent-made"]);
    assert_eq!(ids(&all).len(), 3);
    assert_eq!(all["view"], "agent-made");
    assert_eq!(all["unreviewed"], 3);
    assert_eq!(all["rows"][0]["review_state"], "relayed-overturned");
    assert_eq!(all["rows"][0]["reviewed_by_user"], false);
    assert_eq!(all["rows"][0]["review"]["event_id"], review.as_str());
    assert_eq!(all["rows"][1]["review_state"], "unreviewed");
    assert!(all["rows"][1].get("review").is_none());
    assert_eq!(ids(&queue(&["--unreviewed"])).len(), 3);

    // The ordinary view keeps its shape: plain fact rows, no audit wrapper.
    let plain = queue(&[]);
    assert!(plain.get("view").is_none());
    assert!(
        plain["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r.get("review_state").is_none() && r["kind"] == "decision")
    );
}
