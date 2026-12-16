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
