// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
// SPDX-License-Identifier: Apache-2.0
mod support;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use support::channel_sandbox::ChannelSandbox;

#[test]
fn stream_uses_room_ledger_and_only_the_recipient_can_reply() {
    let room = ChannelSandbox::spawn();
    let run = |args: &[&str], input: &str| {
        let mut p = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(room.cwd())
            .env("HOME", room.home())
            .env_remove("PWD")
            .env("RALLY_HOOKS", "off")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = p.stdin.take().unwrap().write_all(input.as_bytes());
        p.wait_with_output().unwrap()
    };
    let stream = |actor: &str, text: &str| run(&["local-stream", "--tool", actor], text);
    assert!(run(&["init"], "").status.success());
    assert!(!stream("rally", "").status.success());
    assert!(run(&["daemon", "start"], "").status.success());
    let result = stream(
        "test:a",
        "{\"target\":\"test:b\",\"subject\":\"one\"}\n{\"target\":\"test:c\",\"subject\":\"two\"}\n",
    );
    let lines: Vec<Value> = String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert!(result.status.success());
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["ready"], true);
    for r in &lines[1..] {
        assert_eq!(r["committed"], true);
        assert_eq!(r["projection_complete"], true);
        assert_eq!(r["fact"]["from_session_id"], lines[0]["session"]);
    }
    let id = &lines[1]["fact"]["event_id"];
    assert_ne!(*id, lines[2]["fact"]["event_id"]);
    let receipt = format!("{}\n", json!({"ref":id,"subject":"received"}));
    assert!(!stream("test:c", &receipt).status.success());
    assert!(!stream("test:b", receipt.trim()).status.success());
    assert!(
        !stream(
            "test:b",
            "{\"target\":\"test:c\",\"subject\":\"oops\",\"role\":\"system\"}\n"
        )
        .status
        .success()
    );
    assert!(stream("test:b", &receipt).status.success());
    assert!(run(&["daemon", "stop"], "").status.success());
    let replies = run(&["replies", "--ref", id.as_str().unwrap(), "--json"], "");
    assert!(replies.status.success());
    assert!(
        String::from_utf8(replies.stdout)
            .unwrap()
            .contains("received")
    );
}

#[test]
fn direct_messages_replay_in_sequence_and_reject_conflicting_retries() {
    use std::io::{BufRead, BufReader};
    let room = ChannelSandbox::spawn();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rally"));
        command
            .current_dir(room.cwd())
            .env("HOME", room.home())
            .env_remove("PWD")
            .env("RALLY_HOOKS", "off");
        command
    };
    assert!(command().arg("init").output().unwrap().status.success());
    let send = |actor: &str, value: Value| {
        let mut p = command()
            .args(["local-stream", "--tool", actor, "--messages"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(p.stdin.take().unwrap(), "{value}").unwrap();
        let result = p.wait_with_output().unwrap();
        result.status.success().then(|| {
            serde_json::from_slice::<Value>(result.stdout.split(|c| *c == b'\n').nth(1).unwrap())
                .unwrap()
        })
    };
    let listen = |actor: &str, after: &str| {
        let mut p = command()
            .args([
                "local-stream",
                "--tool",
                actor,
                "--listen",
                "--after",
                after,
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(p.stdout.take().unwrap()).lines();
        let _ready = lines.next().unwrap().unwrap();
        let row = serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();
        p.kill().unwrap();
        p.wait().unwrap();
        row
    };
    let a = json!({"target":"b","subject":"one","id":"m1"});
    let first = send("a", a.clone()).unwrap();
    assert_eq!(first["replayed"], false);
    assert_eq!(send("a", a).unwrap()["replayed"], true);
    assert!(send("a", json!({"target":"b","subject":"changed","id":"m1"})).is_none());
    let reply = json!({"ref":"m1","subject":"result","id":"r1"});
    assert!(send("c", reply.clone()).is_none());
    assert_eq!(listen("b", "0")["event_id"], "m1");
    assert_eq!(listen("b", "0")["event_id"], "m1");
    send("a", json!({"target":"b","subject":"two","id":"m2"})).unwrap();
    assert_eq!(listen("b", &first["seq"].to_string())["event_id"], "m2");
    send("b", reply.clone()).unwrap();
    assert_eq!(send("b", reply).unwrap()["replayed"], true);
    assert_eq!(listen("a", "0")["ref"], "m1");
    assert_eq!(listen("b", "0")["event_id"], "m2");
}
