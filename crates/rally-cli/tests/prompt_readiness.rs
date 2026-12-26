// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Use the same visible terminal for run, routes, inject and handoff. A
//! blocked handoff stays readable in the project room without writing bytes.
mod support;

use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use support::{channel_sandbox::ChannelSandbox, rally_cmd::rally_command};

#[test]
fn trust_dialog_blocks_injection_and_probe_until_the_operator_handles_it() {
    let sandbox = ChannelSandbox::spawn();
    let tmux = sandbox.root().join("tmux");
    let screen = sandbox.cwd().join("screen");
    let writes = sandbox.cwd().join("writes");
    fs::write(
        &tmux,
        r#"#!/bin/sh
case "$1" in
 display-message) printf '%%1\t101\t202\t/tmp/readiness.sock\t0\t0\t0\t0\n' ;;
 list-panes) printf 'rally-codex-review-01\n@1\n%%1\n' ;;
 capture-pane)
   if [ ! -e first-capture ]; then
     touch first-capture
     echo '› Ask Codex to do anything'
   else
     cat screen
     if test -f next-screen; then mv next-screen screen; fi
   fi ;;
 send-keys|load-buffer|paste-buffer) echo "$1" >>writes ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&tmux, fs::Permissions::from_mode(0o700)).unwrap();
    let invoke = |args: &[&str], success: bool| {
        let out = rally_command()
            .current_dir(sandbox.cwd())
            .env("HOME", sandbox.home())
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", sandbox.root().display()),
            )
            .env_remove("PWD")
            .env_remove("EASY_TERMINAL_PANE_ID")
            .env_remove("PTYD_SOCKET_PATH")
            .env_remove("RALLY_PTYD_SOCKET")
            .env_remove("RALLY_ET_ROUTER_HEALTH")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(out.status.success(), success, "{args:?}: {out:?}");
        let body = if out.stdout.is_empty() {
            &out.stderr
        } else {
            &out.stdout
        };
        let value: Value = serde_json::from_slice(body).expect("JSON CLI result");
        assert!(!value.to_string().contains("private folder path"));
        value
    };
    let target = "codex:review-01";
    fs::write(
        &screen,
        "private folder path\n› 1. Trust and continue\n2. Back to Agent Command Center\nenter continue",
    )
    .unwrap();
    let launch = invoke(
        &[
            "run",
            "codex",
            "--shared",
            "--name",
            "review",
            "--backend",
            "tmux",
        ],
        true,
    );
    assert_eq!(launch["data"]["run"]["readiness"]["state"], "blocked");
    let routes = invoke(&["routes"], true);
    let route = &routes["data"]["routes"]["items"][0];
    assert_eq!(route["actor"], target);
    assert_eq!(route["state"], "blocked");
    assert_eq!(route["capabilities"]["live_prompt"], false);
    let probe = invoke(&["routes", "--probe", target, "--tool", "sender:1"], false);
    assert!(probe.to_string().contains("Folder trust"), "{probe}");
    let said = invoke(
        &[
            "say",
            "handoff",
            "--tool",
            "sender:1",
            "--target",
            target,
            "--subject",
            "Review tests",
        ],
        true,
    );
    let id = said["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    assert_eq!(said["data"]["delivery"]["status"], "record_only");
    assert!(
        said["data"]["delivery"]["detail"]
            .as_str()
            .unwrap()
            .contains("Folder trust")
    );
    let inject = ["inject", target, "--tool", "sender:1", "--handoff", id];
    invoke(&inject, false);
    let mut urgent = inject.to_vec();
    urgent.push("--urgent");
    assert!(invoke(&urgent, false).to_string().contains("Folder trust"));
    invoke(
        &[
            "inject",
            target,
            "--tool",
            "sender:1",
            "--text",
            "Review tests",
        ],
        false,
    );
    fs::write(&screen, "› unsent draft").unwrap();
    invoke(&inject, false);
    let inbox = invoke(&["inbox", "--tool", target], true);
    assert_eq!(inbox["data"]["inbox"]["count"], 1);
    assert_eq!(inbox["data"]["inbox"]["items"][0]["event_id"], id);
    assert!(!writes.exists());
    assert!(sandbox.read_directives(target, 0).is_empty());

    fs::write(&screen, "› Ask Codex to do anything").unwrap();
    // A sender racing a new Codex launch can see the idle composer first.
    fs::write(sandbox.cwd().join("next-screen"), "› 1. Trust and continue").unwrap();
    invoke(&inject, false);
    assert!(!writes.exists());
    assert!(sandbox.read_directives(target, 0).is_empty());
    fs::write(&screen, "› Ask Codex to do anything").unwrap();
    let output = invoke(&inject, true);
    assert_eq!(output["data"]["inject"]["verified_received"], false);
    assert_eq!(fs::read_to_string(writes).unwrap().lines().count(), 1);
    assert_eq!(sandbox.read_directives(target, 0).len(), 1);
    let routes = invoke(&["routes"], true);
    assert_eq!(
        routes["data"]["routes"]["items"][0]["state"],
        "testing_required"
    );
}
