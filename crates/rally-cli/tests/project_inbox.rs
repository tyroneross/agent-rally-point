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
    assert_eq!(
        warnings,
        run(&["inbox", "--tool", "codex:viewer"])["data"]["delivery_alerts"]
    );
    assert_eq!(
        warnings,
        run(&["inbox", "--tool", "codex:viewer", "--tool", "other:1"])["data"]["delivery_alerts_by_tool"]
            ["codex:viewer"]
    );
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

#[test]
fn only_claim_coverage_for_a_complete_registered_view() {
    let a = ChannelSandbox::spawn();
    let b = ChannelSandbox::spawn();
    let read = |args: &[&str], ok| invoke(a.home(), a.cwd(), args, ok)["data"].clone();
    let query = ["inbox", "--global", "--tool", "t:worker", "--limit", "1"];
    let empty = read(&query, true);
    assert_eq!(empty["complete"], false);
    assert_eq!(empty["coverage"]["registered"], 0);
    register(a.home(), b.cwd(), "peer");
    read(&["enter", "--tool", "t:worker"], true);
    assert_eq!(
        read(&query, true)["coverage"]["current_room_unregistered"],
        true
    );
    let expected = [
        "inbox",
        "--global",
        "--tool",
        "t:worker",
        "--expect-project",
        "peer",
        "--expect-project",
        "local",
    ];
    let gap = read(&expected, false);
    assert_eq!(
        gap["coverage"]["unregistered"],
        serde_json::json!(["local"])
    );
    assert_eq!(gap["complete"], false);
    register(a.home(), a.cwd(), "local");
    assert_eq!(read(&expected, true)["complete"], true);
    let send = |s: &str| {
        read(
            &[
                "--project",
                "peer",
                "say",
                "handoff",
                "--tool",
                "t:sender",
                "--target",
                "t:worker",
                "--subject",
                s,
                "--deliver",
                "record",
            ],
            true,
        )["say"]["fact"]["event_id"]
            .clone()
    };
    let first = send("first");
    send("second");
    let page = read(&query, true);
    assert_eq!(page["complete"], false);
    assert_eq!(
        page["coverage"]["partial_pages"],
        serde_json::json!(["peer"])
    );
    let command = shlex::split(page["projects"][1]["next_command"].as_str().unwrap()).unwrap();
    assert_eq!(&command[..3], &["rally", "--project", "peer"]);
    let next = read(
        &command[1..]
            .iter()
            .filter(|x| x.as_str() != "--json")
            .map(String::as_str)
            .collect::<Vec<_>>(),
        true,
    );
    assert_eq!(
        next["inbox"]["addressed_page"]["items"][0]["event_id"],
        first
    );
}

#[test]
fn bare_targets_warn_and_revisions_cannot_cross_actors_or_run_backwards() {
    let room = ChannelSandbox::spawn();
    let run = |args: &[&str], ok| invoke(room.home(), room.cwd(), args, ok);
    run(&["enter", "--tool", "t:qualified"], true);
    let send = |recipient: &str, subject: &str| {
        run(
            &[
                "say",
                "handoff",
                "--tool",
                "agent:lead",
                "--target",
                recipient,
                "--subject",
                subject,
                "--deliver",
                "record",
            ],
            true,
        )
    };
    let broad = send("t", "Check scope");
    assert!(
        broad["data"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "handoff:bare_target"),
        "{broad}"
    );
    let first = send("t:qualified", "Check first revision");
    let second = send("t:qualified", "Check second revision");
    let id = |data: &Value| {
        data["data"]["say"]["fact"]["event_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let replace = |sender: &str, old: &Value, new: &Value, ok| {
        run(
            &[
                "retract",
                &id(old),
                "--tool",
                sender,
                "--reason",
                "new revision",
                "--superseded-by",
                &id(new),
            ],
            ok,
        )
    };
    let quarantined = run(
        &[
            "say",
            "handoff",
            "--tool",
            "agent:lead",
            "--target",
            "t:qualified",
            "--subject",
            "Archived only",
            "--scope",
            "external-intake",
            "--deliver",
            "record",
        ],
        true,
    );
    replace("agent:lead", &first, &quarantined, false);
    let closed = send("t:qualified", "Already closed");
    run(
        &[
            "say",
            "receipt",
            "--tool",
            "t:qualified",
            "--ref",
            &id(&closed),
            "--subject",
            "Answered",
        ],
        true,
    );
    replace("agent:lead", &first, &closed, false);
    replace("agent:lead", &broad, &first, false);
    replace("agent:lead", &second, &first, false);
    replace("t:qualified", &first, &second, false);
    replace("agent:lead", &first, &second, true);
    let inbox = run(&["inbox", "--tool", "t:qualified"], true);
    assert_eq!(inbox["data"]["inbox"]["count"], 1);
    assert_eq!(inbox["data"]["inbox"]["items"][0]["event_id"], id(&second));
}
