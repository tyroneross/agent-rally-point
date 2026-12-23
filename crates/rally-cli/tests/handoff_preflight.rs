// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

mod support;

use serde_json::{Deserializer, Value};
use std::process::Output;
use support::{channel_sandbox::ChannelSandbox, envelope, rally_cmd::rally_command};

const TARGET: &str = "fixture:recipient";

fn handoff(room: &ChannelSandbox, options: &[&str]) -> Output {
    rally_command()
        .current_dir(room.cwd())
        .env("HOME", room.home())
        .env_remove("PWD")
        .args([
            "say",
            "handoff",
            "--json",
            "--tool",
            "fixture:sender",
            "--target",
            TARGET,
            "--subject",
            "Review the plan",
            "--summary",
            &"long request ".repeat(200),
            "--deliver",
            "local",
        ])
        .args(options)
        .output()
        .unwrap()
}

#[test]
fn external_uri_is_refused_before_any_ledger_write() {
    let room = ChannelSandbox::spawn();
    let seq = || {
        room.rally_json(&["room", "--json"])["data"]["room"]["max_seq"]
            .as_u64()
            .expect("room sequence")
    };
    let before = seq();
    let path = room.home().join("plan.md");
    let out = handoff(&room, &["--uri", path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let body = if out.stdout.is_empty() {
        &out.stderr
    } else {
        &out.stdout
    };
    let error: Value = serde_json::from_slice(body).unwrap();
    for needle in ["handoff_external_intake", "--evidence", "--audit-only"] {
        envelope::assert_refusal(&error, needle);
    }
    assert_eq!(
        seq(),
        before,
        "refusal must not append a quarantined handoff"
    );
}

fn check_sent(room: &ChannelSandbox, options: &[&str], eligible: bool) {
    let out = handoff(room, options);
    assert!(out.status.success(), "{out:?}");
    let response: Value = serde_json::from_slice(&out.stdout).unwrap();
    envelope::reject_watchdog(&response, "send");
    let data = &response["data"];
    let event = data["say"]["fact"]["event_id"].as_str().unwrap();
    let summary = &data["ack_summary"];
    assert_eq!(summary["event_id"], event);
    assert_eq!(summary["committed"], true);
    assert_eq!(summary["inbox_eligible"], eligible);
    assert_eq!(summary["delivery"], "record_only");
    assert_eq!(
        summary["reply"],
        if eligible {
            "unconfirmed"
        } else {
            "not_applicable"
        }
    );
    assert_eq!(data["say"]["committed"], true);
    assert_eq!(data["delivery"]["status"], "record_only");

    // A sender that truncates stdout must still see the entire acknowledgment summary.
    let prefix = String::from_utf8_lossy(&out.stdout[..1200]);
    let (_, rest) = prefix
        .split_once("\"ack_summary\"")
        .expect("summary in first 1200 bytes");
    let (_, value) = rest.split_once(':').unwrap();
    let first = Deserializer::from_str(value)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(&first, summary);

    let result = room.rally_json(&["inbox", "--tool", TARGET, "--json"]);
    let inbox = &result["data"]["inbox"];
    assert_eq!(inbox["count"], u8::from(eligible));
    assert_eq!(inbox["addressed_page"]["total"], u8::from(eligible));
    if eligible {
        assert_eq!(inbox["items"][0]["event_id"], event);
    } else {
        assert!(
            data["say"]["fact"]["scope"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == "external-intake")
        );
    }
}

#[test]
fn external_uri_with_explicit_audit_only_stays_out_of_inbox() {
    let room = ChannelSandbox::spawn();
    let path = room.home().join("plan.md");
    check_sent(
        &room,
        &["--uri", path.to_str().unwrap(), "--audit-only"],
        false,
    );
}

#[test]
fn external_evidence_does_not_change_handoff_scope() {
    let room = ChannelSandbox::spawn();
    let path = room.home().join("plan.md");
    check_sent(&room, &["--evidence", path.to_str().unwrap()], true);
}

#[test]
fn repo_local_uri_reaches_inbox() {
    let room = ChannelSandbox::spawn();
    let path = room.cwd().join("plan.md");
    check_sent(&room, &["--uri", path.to_str().unwrap()], true);
}

#[test]
fn path_scope_resource_and_incompatible_options_fail_closed() {
    let room = ChannelSandbox::spawn();
    let path = room.home().join("outside.md");
    let path = path.to_str().unwrap();
    for flag in ["--scope", "--resource", "--path"] {
        let output = handoff(&room, &[flag, &format!("file:{path}")]);
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains(flag));
    }
    for args in [
        &["--audit-only"][..],
        &["--uri", path, "--audit-only", "--ack-within", "2h"],
    ] {
        assert_eq!(handoff(&room, args).status.code(), Some(2));
    }
}

#[test]
fn default_audit_never_requests_a_wake_or_an_answer() {
    let room = ChannelSandbox::spawn();
    let outside = room.home().join("plan.md");
    let output = room.rally_json(&[
        "say",
        "handoff",
        "--tool",
        "fixture:sender",
        "--target",
        TARGET,
        "--subject",
        "Retain this outside plan",
        "--uri",
        outside.to_str().unwrap(),
        "--audit-only",
        "--json",
    ]);
    let data = &output["data"];
    assert_eq!(data["delivery"]["mode"], "local");
    assert_eq!(data["delivery"]["status"], "record_only");
    assert!(data["delivery"]["wake_event_id"].is_null());
    let id = data["ack_summary"]["event_id"].as_str().unwrap();
    let replies = room.rally_json(&["replies", "--ref", id, "--json"]);
    assert_eq!(
        replies["data"]["replies"]["rows"][0]["reply"]["state"],
        "not_applicable"
    );
    let legacy = room.rally_json(&[
        "say",
        "handoff",
        "--tool",
        "fixture:sender",
        "--target",
        TARGET,
        "--subject",
        "Retain explicit marker",
        "--scope",
        "external-intake",
        "--deliver",
        "record",
        "--json",
    ]);
    assert_eq!(legacy["data"]["ack_summary"]["inbox_eligible"], false);
}

#[test]
fn offline_target_can_ack_before_inbox_is_read() {
    let room = ChannelSandbox::spawn();
    let sent = room.rally_json(&[
        "say",
        "handoff",
        "--tool",
        "fixture:sender",
        "--target",
        TARGET,
        "--subject",
        "Review this",
        "--json",
    ]);
    let summary = &sent["data"]["ack_summary"];
    assert_eq!(summary["delivery"], "record_only");
    assert_eq!(summary["inbox_eligible"], true);
    assert_eq!(summary["reply"], "unconfirmed");
    let id = summary["event_id"].as_str().unwrap();
    let reply = |actor| {
        room.rally_try(&[
            "say",
            "handoff",
            "--tool",
            actor,
            "--ref",
            id,
            "--handoff-state",
            "acked",
            "--subject",
            "Received",
            "--deliver",
            "local",
            "--json",
        ])
    };
    assert!(!reply("fixture:other").status.success());
    let ack = reply(TARGET);
    assert!(ack.status.success(), "{ack:?}");
    let inbox = room.rally_json(&["inbox", "--tool", TARGET, "--json"]);
    assert_eq!(inbox["data"]["inbox"]["count"], 0);
    let result = room.rally_json(&["replies", "--ref", id, "--json"]);
    let status = &result["data"]["replies"]["rows"][0]["reply"];
    assert_eq!(status["state"], "acked");
    assert_eq!(status["by"], TARGET);
}
