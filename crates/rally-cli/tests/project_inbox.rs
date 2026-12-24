// SPDX-License-Identifier: Apache-2.0
mod support;

use serde_json::Value;
use std::{fs, path::Path};
use support::{channel_sandbox::ChannelSandbox, rally_cmd::rally_command};

fn invoke(home: &Path, cwd: &Path, args: &[&str], ok: bool) -> Value {
    let out = rally_command()
        .current_dir(cwd)
        .env("HOME", home)
        .env_remove("PWD")
        .env_remove("GITHUB_RUN_ID")
        .env_remove("RALLY_NO_GLOBAL_INDEX")
        .env_remove("RALLY_GLOBAL_INDEX")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(out.status.success(), ok, "{args:?} {out:?}");
    let v: Value = serde_json::from_slice(if out.stdout.is_empty() {
        &out.stderr
    } else {
        &out.stdout
    })
    .unwrap();
    if ok {
        assert_eq!(v["ok"], true, "{v}");
    }
    v
}

fn register(home: &Path, root: &Path, name: &str) {
    invoke(home, root, &["enter", "--tool", "codex:viewer"], true);
    invoke(home, root, &["projects", "--register", name], true);
}

#[test]
fn project_owns_message_and_reply_while_global_inbox_only_lists_pointers() {
    let a = ChannelSandbox::spawn();
    let b = ChannelSandbox::spawn();
    register(a.home(), a.cwd(), "source");
    register(a.home(), b.cwd(), "owner");
    let run = |args: &[&str]| invoke(a.home(), a.cwd(), args, true);
    let send = run(&[
        "--project",
        "owner",
        "say",
        "handoff",
        "--tool",
        "codex:sender",
        "--target",
        "codex:peer",
        "--subject",
        "private-request",
        "--summary",
        "private-content",
        "--deliver",
        "record",
    ]);
    let id = send["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    let inbox = || {
        run(&[
            "inbox",
            "--tool",
            "codex:peer",
            "--global",
            "--timeout-ms",
            "3000",
        ])
    };
    let refs = inbox();
    assert_eq!(
        refs["data"]["projects"][0]["items"][0]["event_id"], id,
        "{refs}"
    );
    assert_eq!(refs["data"]["projects"][1]["total"], 0);
    assert!(!refs.to_string().contains("private-"));
    let dir = run(&["projects"]);
    assert!(
        dir["data"]["projects"][0]["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["tool"] == "codex:sender")
    );
    assert_ne!(
        dir["data"]["projects"][0]["project_id"],
        dir["data"]["projects"][1]["project_id"]
    );
    let project_index =
        fs::read_to_string(a.home().join(".agent-rally-point/rooms/v1/projects.json")).unwrap();
    for forbidden in ["private-", "codex:peer", id] {
        assert!(!project_index.contains(forbidden));
    }
    assert!(run(&["locate", id])["data"]["locate"]["located"].is_null());
    assert_eq!(
        run(&["--project", "owner", "locate", id])["data"]["locate"]["located"]["fact"]["summary"],
        "private-content"
    );
    let local = run(&["--project", "owner", "inbox", "--tool", "codex:peer"]);
    let ack = local["data"]["inbox"]["items"][0]["ack_command"]
        .as_str()
        .unwrap();
    let args = shlex::split(ack).unwrap();
    assert_eq!(&args[..3], &["rally", "--project", "owner"]);
    let reply = run(&args[1..]
        .iter()
        .filter(|s| s.as_str() != "--json")
        .map(String::as_str)
        .collect::<Vec<_>>());
    assert_eq!(reply["data"]["say"]["fact"]["ref"], id);
    assert!(
        reply["data"]["say"]["fact"]["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| !m.as_str().unwrap().starts_with("ack-by:"))
    );
    let after = inbox();
    let owner = &after["data"]["projects"][0];
    assert_eq!(owner["unanswered_count"], 0, "{after}");
    assert_eq!(owner["accepted_open"], 1);
    assert_eq!(owner["items"][0]["unanswered"], false);
    assert!(!after.to_string().contains("private-"));
    for path in fs::read_dir(a.cwd().join(".rally/log")).unwrap().flatten() {
        if path.path().extension().is_some_and(|e| e == "jsonl") {
            let log = fs::read_to_string(path.path()).unwrap();
            assert!(!log.contains(id) && !log.contains("private-"));
        }
    }
}

#[test]
fn never_fall_back_to_current_room_on_duplicate_missing_or_replaced_project() {
    let a = ChannelSandbox::spawn();
    let b = ChannelSandbox::spawn();
    register(a.home(), b.cwd(), "owner");
    register(a.home(), a.cwd(), "source");
    let fail = |args: &[&str]| invoke(a.home(), a.cwd(), args, false);
    fail(&["projects", "--register", "owner"]);
    fail(&["projects", "--register", "second-alias"]);
    fail(&["projects", "--register", "../escape"]);
    fs::write(
        b.cwd().join(".rally/project-id"),
        uuid::Uuid::new_v4().to_string(),
    )
    .unwrap();
    let view = fail(&["inbox", "--global", "--tool", "codex:peer"]);
    assert_eq!(view["data"]["complete"], false);
    assert_eq!(view["data"]["projects"][0]["unavailable"], true);
    for name in ["owner", "unknown"] {
        fail(&[
            "--project",
            name,
            "say",
            "handoff",
            "--tool",
            "codex:sender",
            "--target",
            "codex:peer",
            "--subject",
            "never store",
        ]);
    }
    assert_eq!(
        invoke(a.home(), a.cwd(), &["inbox", "--tool", "codex:peer"], true)["data"]["inbox"]["count"],
        0
    );
    invoke(a.home(), a.cwd(), &["projects", "--forget", "owner"], true);
    assert!(b.cwd().join(".rally/log").is_dir());
}

#[test]
fn stopped_recipient_alert_reaches_sender_before_deadline_and_clears_on_reply() {
    let room = ChannelSandbox::spawn();
    register(room.home(), room.cwd(), "pilot");
    let run = |args: &[&str]| invoke(room.home(), room.cwd(), args, true);
    let launched = run(&[
        "run",
        "claude",
        "--name",
        "lost",
        "--backend",
        "tmux",
        "--shared",
        "--tmux-bin",
        "/usr/bin/true",
    ]);
    let session = &launched["data"]["run"]["session"];
    let target = session["tool"].as_str().unwrap();
    let handoff = run(&[
        "say",
        "handoff",
        "--tool",
        "codex:viewer",
        "--target",
        target,
        "--subject",
        "private assignment",
        "--deliver",
        "record",
    ]);
    let id = handoff["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    run(&[
        "stop",
        session["session_id"].as_str().unwrap(),
        "--tmux-bin",
        "/usr/bin/false",
    ]);
    let alerts = || {
        run(&["inbox","--global","--tool","codex:viewer"])["data"]["projects"][0]["delivery_alerts"].clone()
    };
    let next = run(&["next", "--tool", "codex:viewer", "--audit"]);
    assert!(next["data"]["overdue_handoffs"].is_null());
    let warnings = alerts();
    assert_eq!(warnings, next["data"]["delivery_alerts"]);
    assert_eq!(warnings[0]["event_id"], id);
    assert_eq!(warnings[0]["reason"], "recipient_stopped");
    assert_eq!(warnings[0]["retry_allowed"], false);
    assert!(!warnings.to_string().contains("private"));
    run(&[
        "say",
        "handoff",
        "--tool",
        target,
        "--ref",
        id,
        "--handoff-state",
        "accepted",
        "--subject",
        "Accepted",
        "--deliver",
        "local",
    ]);
    assert_eq!(alerts()[0]["reason"], "recipient_stopped");
    run(&[
        "say",
        "receipt",
        "--tool",
        target,
        "--ref",
        id,
        "--subject",
        "Acknowledged",
    ]);
    assert!(alerts().as_array().unwrap().is_empty());
}
