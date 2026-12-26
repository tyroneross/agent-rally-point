// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
// SPDX-License-Identifier: Apache-2.0

mod support;
use serde_json::Value;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};
use support::channel_sandbox::ChannelSandbox;

struct Watch(Child);
impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn rally(s: &ChannelSandbox) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_rally"));
    c.current_dir(s.cwd())
        .env("HOME", s.home())
        .env_remove("PWD")
        .env_remove("RALLY_MANAGED_SESSION_MODE")
        .env_remove("RALLY_WATCH_ORIGIN")
        .env("RALLY_SESSION_ID", "watch-fixture")
        .env("RALLY_DAEMON_AUTOSTART", "0")
        .env("PTYD_SOCKET_PATH", s.root().join("absent.sock"));
    c
}

#[test]
fn burst_drains_without_another_write_and_uncertain_effects_do_not_repeat() {
    let s = ChannelSandbox::spawn();
    let post = || {
        let o = rally(&s)
            .args([
                "say",
                "artifact",
                "--tool",
                "test:source",
                "--subject",
                "external",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(o.status.success(), "{:?}", o);
    };
    post();
    // First callback: one self-write plus a concurrent external writer.
    // Second callback: only its own write. Both exit with unknown effects.
    let script = r#"
      "$TEST_BIN" say artifact --tool test:adapter --subject self >/dev/null || exit 42
      if [ ! -e called ]; then
        touch called
        env -u RALLY_WATCH_ORIGIN "$TEST_BIN" say artifact --tool test:source --subject concurrent >/dev/null || exit 43
      fi
      exit 7
    "#;
    let mut w = Watch(
        rally(&s)
            .env("TEST_BIN", env!("CARGO_BIN_EXE_rally"))
            .args([
                "watch",
                "--json",
                "--interval",
                "1",
                "--max-interval",
                "1",
                "--on-activity",
                script,
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let reader = BufReader::new(w.0.stdout.take().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in reader.lines().map_while(Result::ok) {
            if tx
                .send(serde_json::from_str::<Value>(&line).unwrap())
                .is_err()
            {
                break;
            }
        }
    });
    let next = || rx.recv_timeout(Duration::from_secs(6)).unwrap();
    assert_eq!(next()["event"], "heartbeat");
    post();
    let mut deliveries = Vec::new();
    let mut own = false;
    for _ in 0..15 {
        let e = next();
        match e["event"].as_str().unwrap() {
            "delivery" => {
                assert_eq!(e["exit_code"], 7, "{e}");
                assert_eq!(e["outcome"], "uncertain");
                deliveries.push(e);
            }
            "delivery_self" => own = true,
            "heartbeat" if own => break,
            _ => {}
        }
    }
    assert!(own);
    assert_eq!(deliveries.len(), 2, "{deliveries:?}");
    assert_eq!(deliveries[0]["to_seq"], deliveries[1]["from_seq"]);
    assert!(
        deliveries[1]["to_seq"].as_i64().unwrap()
            >= deliveries[1]["from_seq"].as_i64().unwrap() + 2
    );
}

#[test]
fn callback_resumes_offline_activity_without_repeating_attempts() {
    let s = ChannelSandbox::spawn();
    let post = || {
        let output = rally(&s)
            .args([
                "say",
                "artifact",
                "--tool",
                "t:source",
                "--subject",
                "change",
                "--json",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    post();
    let spawn = || {
        let mut w = Watch(
            rally(&s)
                .env("TEST_BIN", env!("CARGO_BIN_EXE_rally"))
                .args([
                    "watch",
                    "--json",
                    "--interval",
                    "1",
                    "--max-interval",
                    "1",
                    "--on-activity",
                    r#"
                    echo "$RALLY_TO_SEQ" >> callbacks
                    if [ -e interrupt ]; then
                      "$TEST_BIN" say artifact --tool t:self --subject self >/dev/null || exit 42
                      touch wrote
                      sleep 2
                    fi
                    "#,
                ])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let reader = BufReader::new(w.0.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in reader.lines().map_while(Result::ok) {
                if tx
                    .send(serde_json::from_str::<Value>(&line).unwrap())
                    .is_err()
                {
                    break;
                }
            }
        });
        (w, move || rx.recv_timeout(Duration::from_secs(5)).unwrap())
    };
    let (watch, read) = spawn();
    let head = read();
    assert_eq!(head["event"], "heartbeat");
    drop(watch);
    post();
    let (watch, read) = spawn();
    let recovered = read();
    assert_eq!(recovered["mode"], "recovery");
    assert_eq!(recovered["from_seq"], head["seq"]);
    assert_eq!(read()["outcome"], "exited_ok");
    assert_eq!(read()["event"], "heartbeat");
    drop(watch);
    let (watch, read) = spawn();
    assert_eq!(read()["event"], "heartbeat");
    let delivered = std::fs::read_to_string(s.cwd().join("callbacks")).unwrap();
    assert_eq!(delivered.trim(), recovered["to_seq"].to_string());

    // Interrupt after the callback posts a self-write. Its own wake must
    // not trigger another invocation on restart.
    std::fs::write(s.cwd().join("interrupt"), "").unwrap();
    post();
    for _ in 0..200 {
        if s.cwd().join("wrote").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(s.cwd().join("wrote").exists());
    drop(watch);
    let (_watch, read) = spawn();
    assert_eq!(read()["outcome"], "uncertain");
    assert_eq!(read()["event"], "heartbeat");
    assert_eq!(
        std::fs::read_to_string(s.cwd().join("callbacks"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}
