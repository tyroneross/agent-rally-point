// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
// SPDX-License-Identifier: Apache-2.0

mod support;
use serde_json::Value;
use std::process::Command;
use support::channel_sandbox::ChannelSandbox;

fn run(s: &ChannelSandbox, actor: &str, args: &[&str]) -> Value {
    let o = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(s.cwd())
        .env("HOME", s.home())
        .env_remove("PWD")
        .env("RALLY_DAEMON_AUTOSTART", "0")
        // The workflow run ID outranks local leases and is shared by both actors.
        .env_remove("GITHUB_ACTIONS")
        .env_remove("GITHUB_RUN_ID")
        .env("RALLY_SESSION_ID", actor)
        .env_remove("RALLY_MANAGED_SESSION_MODE")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&o.stderr)
    );
    let d: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(d["ok"], true, "{d}");
    d["data"].clone()
}

#[test]
fn accepted_work_survives_reconnect_without_a_false_risk() {
    let s = ChannelSandbox::spawn();
    let sent = run(
        &s,
        "sender",
        &[
            "say",
            "handoff",
            "--tool",
            "fixture:s",
            "--target",
            "fixture:r",
            "--subject",
            "review",
            "--deliver",
            "local",
            "--ack-within",
            "1s",
        ],
    );
    let id = sent["say"]["fact"]["event_id"].as_str().unwrap();
    let observe = || {
        run(
            &s,
            "sender",
            &["replies", "--ref", id, "--progress-within", "1s"],
        )["replies"]["rows"][0]
            .clone()
    };
    let checkpoint = |subject: &str| {
        run(
            &s,
            "receiver",
            &[
                "say",
                "handoff",
                "--tool",
                "fixture:r",
                "--ref",
                id,
                "--target",
                "fixture:s",
                "--handoff-state",
                "accepted",
                "--subject",
                subject,
                "--deliver",
                "record",
            ],
        )
    };
    checkpoint("accepted");
    std::thread::sleep(std::time::Duration::from_millis(1200));
    let next = run(&s, "sender", &["next", "--tool", "fixture:s"]);
    assert!(next["overdue_handoffs"].is_null(), "{next}");
    assert_eq!(next["overdue_handoffs_total"].as_u64().unwrap_or(0), 0);
    let stale = observe();
    assert_eq!(
        stale["assignment"]["diagnosis"], "progress_overdue",
        "{stale}"
    );
    assert_eq!(stale["assignment"]["next_action"], "request_checkpoint");
    assert_eq!(
        run(&s, "receiver", &["inbox", "--tool", "fixture:r"])["inbox"]["accepted_open"],
        1
    );
    checkpoint("accepted");
    assert_eq!(observe()["reply"]["history"].as_array().unwrap().len(), 1);
    checkpoint("tests started");
    let updated = run(
        &s,
        "sender",
        &["replies", "--ref", id, "--progress-within", "1m"],
    )["replies"]["rows"][0]
        .clone();
    assert_eq!(updated["assignment"]["diagnosis"], "accepted", "{updated}");
    assert_eq!(updated["reply"]["history"].as_array().unwrap().len(), 2);
    assert_eq!(
        updated["assignment"]["first_response_at"],
        stale["assignment"]["first_response_at"]
    );
    run(
        &s,
        "receiver",
        &[
            "say",
            "artifact",
            "--tool",
            "fixture:r",
            "--subject",
            "result",
            "--ref",
            id,
            "--evidence",
            "test-report",
        ],
    );
    let done = observe();
    assert_eq!(done["reply"]["state"], "done");
    assert_eq!(done["assignment"]["next_action"], "verify_evidence");
}

#[test]
fn impossible_wait_fails_before_delivery() {
    let s = ChannelSandbox::spawn();
    let out = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(s.cwd())
        .env("HOME", s.home())
        .env("RALLY_HOOK_TIMEOUT_MS", "1000")
        .args([
            "inject",
            "fixture:r",
            "--tool",
            "fixture:s",
            "--handoff",
            "no-such-id",
            "--wait-ack",
            "--timeout-seconds",
            "5",
            "--json",
        ])
        .output()
        .unwrap();
    let msg = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success() && msg.contains("ack_budget_conflict"),
        "{msg}"
    );
}

#[cfg(not(debug_assertions))]
#[test]
fn release_rejects_fixture_intent_before_dispatch() {
    let s = ChannelSandbox::spawn();
    for key in [
        "RALLY_TASK_AGENT_BIN",
        "RALLY_TEST_RUN_PRELAUNCH_RECORD_FAILURE",
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(s.cwd())
            .env("HOME", s.home())
            .env(key, "")
            .env("PATH", "/usr/bin:/bin")
            .args([
                "run",
                "codex",
                "--task",
                "fixture",
                "--backend",
                "tmux",
                "--tmux-bin",
                "/usr/bin/false",
                "--json",
            ])
            .output()
            .unwrap();
        let msg = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !out.status.success() && msg.contains("task_fixture_unavailable"),
            "{msg}"
        );
    }
}

#[test]
fn slow_optional_pane_lookup_preserves_room() {
    let s = ChannelSandbox::spawn();
    let path = s.root().join("test.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rally"))
        .current_dir(s.cwd())
        .env("HOME", s.home())
        .env("RALLY_DAEMON_AUTOSTART", "0")
        .env("RALLY_PTYD_SOCKET", &path)
        .env("PTYD_SOCKET_PATH", &path)
        .args(["room", "--tool", "fixture:r", "--json"])
        .output()
        .unwrap();
    let d: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(d["ok"], true, "{d}");
    let row = &d["data"]["agent_injectability"][0];
    assert_eq!(row["status"], "pane_probe_incomplete", "{d}");
    assert_eq!(row["injectable"], false);
}

#[test]
fn unavailable_route_requires_explicit_local_intent() {
    let s = ChannelSandbox::spawn();
    let path = s.root().join("blocked.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let send = |mode: &str| {
        Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(s.cwd())
            .env("HOME", s.home())
            .env("RALLY_DAEMON_AUTOSTART", "0")
            .env("RALLY_PTYD_SOCKET", &path)
            .env("PTYD_SOCKET_PATH", &path)
            .env("RALLY_HOOK_TIMEOUT_MS", "1500")
            .args([
                "say",
                "handoff",
                "--tool",
                "fixture:s",
                "--target",
                "fixture:r",
                "--subject",
                "review",
                "--deliver",
                mode,
                "--json",
            ])
            .output()
            .unwrap()
    };
    let rejected = send("record");
    let msg = format!(
        "{}{}",
        String::from_utf8_lossy(&rejected.stdout),
        String::from_utf8_lossy(&rejected.stderr)
    );
    assert!(
        !rejected.status.success() && msg.contains("handoff_route_incomplete"),
        "{msg}"
    );
    let posted = send("local");
    let d: Value = serde_json::from_slice(&posted.stdout).unwrap();
    assert_eq!(d["data"]["delivery"]["mode"], "local", "{d}");
    assert_eq!(d["data"]["delivery"]["status"], "record_only");
    assert_eq!(
        run(&s, "receiver", &["inbox", "--tool", "fixture:r"])["inbox"]["count"],
        1
    );
}

#[test]
fn worker_guide_preserves_assignment_through_progress_until_evidence() {
    let s = ChannelSandbox::spawn();
    let actor = "fixture:r";
    let sent = run(
        &s,
        "sender",
        &[
            "say",
            "handoff",
            "--tool",
            "fixture:s",
            "--target",
            actor,
            "--subject",
            "review $(touch trap)",
            "--deliver",
            "local",
        ],
    );
    let id = sent["say"]["fact"]["event_id"].as_str().unwrap();
    let enter = run(&s, "receiver", &["enter", "--tool", actor]);
    assert_eq!(
        enter["capability_discovery"]["lifecycle"]["next"],
        serde_json::json!(["rally", "next", "--tool", actor, "--json"])
    );
    run(&s, "receiver", &["ack", "--tool", actor]);
    let read = || run(&s, "receiver", &["next", "--tool", actor]);
    let next = read();
    let guide = &next["capability_discovery"]["lifecycle"]["handoff"];
    assert_eq!(guide["event_id"], id);
    assert!(!guide.to_string().contains("touch trap"));
    assert!(guide["first"].as_str().unwrap().contains("ack_command"));
    assert!(
        !next["next"]["suggested_commands"]
            .to_string()
            .contains("resolve")
    );
    assert_eq!(next["next"]["completion"]["record_kind"], "artifact");
    let invoke = |action: &str, reference: &str| {
        let argv = guide["argv_templates"][action].as_array().unwrap();
        let args: Vec<_> = argv[1..argv.len() - 1]
            .iter()
            .map(|v| match v.as_str().unwrap() {
                "<path>" => "review.txt",
                "<claim-id>" | "<blocker-id>" => reference,
                "<intent>" => "review file",
                "<progress or decision needed>" => "review started",
                "<result>" => "review complete",
                "<check and outcome>" => "checked review.txt",
                "<reason>" => "finished",
                "<decision needed>" => "confirm scope",
                arg => arg,
            })
            .collect();
        run(&s, "receiver", &args)
    };
    invoke("checkpoint", "");
    let resume = read();
    assert_eq!(resume["next"]["inbox"]["accepted_open"], 1);
    assert!(
        resume["capability_discovery"]["lifecycle"]["handoff"]["first"]
            .as_str()
            .unwrap()
            .contains("resuming")
    );
    let claim = invoke("claim", "");
    invoke("check", "");
    invoke("working", "");
    let blocker = invoke("blocker", "");
    assert_eq!(blocker["say"]["fact"]["ref"], id);
    let bid = blocker["say"]["fact"]["event_id"].as_str().unwrap();
    invoke("blocked", bid);
    let blocked = read();
    let lifecycle = &blocked["capability_discovery"]["lifecycle"];
    assert_eq!(
        lifecycle["handoff"]["argv_templates"]["resolve_blocker"],
        guide["argv_templates"]["resolve_blocker"]
    );
    let resolved = invoke("resolve_blocker", bid);
    assert_eq!(resolved["say"]["fact"]["ref"], bid);
    invoke("check", "");
    invoke("working", "");
    invoke("result", "");
    invoke(
        "release",
        claim["say"]["fact"]["event_id"].as_str().unwrap(),
    );
    let result = run(&s, "sender", &["replies", "--ref", id]);
    assert_eq!(
        result["replies"]["rows"][0]["assignment"]["next_action"],
        "verify_evidence"
    );
    assert!(read()["capability_discovery"]["lifecycle"]["handoff"].is_null());
}
