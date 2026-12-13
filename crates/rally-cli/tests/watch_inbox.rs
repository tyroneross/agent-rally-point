// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0
mod support;
use serde_json::Value;
use std::process::Command;
use support::channel_sandbox::ChannelSandbox;

#[test]
fn watch_inbox_scopes_recovery_to_the_requested_tool() {
    let room = ChannelSandbox::spawn();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(room.cwd())
            .env("HOME", room.home())
            .env_remove("PWD")
            .env("RALLY_HOOKS", "off")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["init"]).status.success());
    for target in ["pilot:a", "pilot:b"] {
        assert!(
            run(&[
                "say",
                "handoff",
                "--tool",
                "pilot:sender",
                "--target",
                target,
                "--subject",
                target
            ])
            .status
            .success()
        );
    }
    assert!(
        !run(&["watch", "--inbox", "--json", "--once"])
            .status
            .success()
    );
    let result = run(&[
        "watch",
        "--inbox",
        "--json",
        "--tool",
        "pilot:a",
        "--interval",
        "1",
        "--max-interval",
        "1",
        "--duration-hours",
        "0.0002",
        "--poll",
    ]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let pages: Vec<Value> = String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .filter(|v| v["event"] == "inbox")
        .collect();
    assert!(pages.len() >= 2);
    for v in pages {
        let items = v["page"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["target"], "pilot:a");
        assert_eq!(items[0]["subject"], "pilot:a");
    }
}

#[test]
fn two_live_watchers_leave_the_room_writable() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::Duration;
    let room = ChannelSandbox::spawn();
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rally"));
        cmd.current_dir(room.cwd())
            .env("HOME", room.home())
            .env_remove("PWD")
            .env("RALLY_HOOKS", "off");
        cmd
    };
    assert!(command().arg("init").output().unwrap().status.success());
    let mut watchers = Vec::new();
    let (tx, rx) = mpsc::channel();
    for target in ["pilot:a", "pilot:b"] {
        let mut watcher = command()
            .args([
                "watch",
                "--json",
                "--inbox",
                "--tool",
                target,
                "--duration-hours",
                "0.006",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pipe = watcher.stdout.take().unwrap();
        watchers.push(watcher);
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && v["event"] == "inbox"
                {
                    let _ = tx.send((target, v));
                }
            }
        });
    }
    let check = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut ready = std::collections::BTreeSet::new();
        while ready.len() < 2 {
            ready.insert(rx.recv_timeout(Duration::from_secs(6)).unwrap().0);
        }
        let sent = command()
            .args([
                "say",
                "handoff",
                "--tool",
                "pilot:s",
                "--target",
                "pilot:a",
                "--subject",
                "one",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(
            sent.status.success(),
            "{}",
            String::from_utf8_lossy(&sent.stderr)
        );
        let id=serde_json::from_slice::<Value>(&sent.stdout).unwrap()["data"]["say"]["fact"]["event_id"].clone();
        let until = std::time::Instant::now() + Duration::from_secs(6);
        loop {
            let (target, v) = rx
                .recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
                .unwrap();
            let rows = v["page"]["items"].as_array().unwrap();
            assert!(rows.iter().all(|r| r["target"] == target));
            if rows.iter().any(|r| r["event_id"] == id) {
                assert_eq!(target, "pilot:a");
                break;
            }
        }
    }));
    for mut watcher in watchers {
        let _ = watcher.kill();
        let _ = watcher.wait();
    }
    if let Err(e) = check {
        std::panic::resume_unwind(e);
    }
}
