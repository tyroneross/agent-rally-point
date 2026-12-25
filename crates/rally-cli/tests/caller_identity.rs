// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! The agent, its hooks and a Git hook must agree on who is acting.

use serde_json::Value;
use std::io::Write;
use std::process::{Command, Output, Stdio};

#[path = "support/rally_cmd.rs"]
mod rally_cmd;
#[path = "../../test-support/temp_root.rs"]
mod temp_root;
use temp_root::TempRoot;

const SID: &str = "2160c6d3-d8af-4df8-b43e-09dab5da091c";
const CLAUDE: (&str, &str) = ("CLAUDE_CODE_SESSION_ID", SID);

struct Repo(TempRoot);

impl Repo {
    fn new(name: &str) -> Self {
        let root = TempRoot::new(name);
        std::fs::create_dir_all(root.join("home")).unwrap();
        let repo = Self(root);
        let git = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&repo.0)
            .status()
            .unwrap();
        assert!(git.success());
        std::fs::write(repo.0.join("a.txt"), "1").unwrap();
        repo.ok(&["init", "--json"], &[]);
        repo
    }

    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut command = rally_cmd::rally_command();
        // GITHUB_RUN_ID makes the CI job the session, ahead of any host session.
        command.env_remove("GITHUB_RUN_ID");
        command
            .args(args)
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env("RALLY_DAEMON_AUTOSTART", "0")
            .envs(env.iter().copied());
        command
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.command(args, env).output().unwrap()
    }

    fn ok(&self, args: &[&str], env: &[(&str, &str)]) -> Value {
        let output = self.run(args, env);
        assert!(output.status.success(), "{args:?}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap_or(Value::Null)
    }

    /// The native before-write hook, fed the envelope a host sends.
    fn hook(&self, env: &[(&str, &str)]) {
        let file = self.0.join("a.txt");
        let envelope = serde_json::json!({
            "session_id": SID, "cwd": &*self.0, "hook_event_name": "PreToolUse",
            "tool_name": "Edit", "tool_input": {"file_path": file}
        });
        let mut child = self
            .command(&["hook", "before-write", "--tool", "claude_code"], env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(envelope.to_string().as_bytes()).unwrap();
        drop(stdin);
        assert!(child.wait_with_output().unwrap().status.success());
    }
}

#[test]
fn whoami_names_the_host_session_and_explains_ambiguity() {
    let repo = Repo::new("whoami");
    let me = repo.ok(&["whoami", "--json"], &[CLAUDE]);
    let whoami = &me["data"]["whoami"];
    assert_eq!(whoami["tool"], format!("claude_code:{SID}"));
    assert_eq!(whoami["caller"]["source"], "CLAUDE_CODE_SESSION_ID");
    assert_eq!(
        whoami["session_identity"]["session_id"],
        format!("sess:parent:{SID}#live")
    );

    let nested = [CLAUDE, ("CODEX_THREAD_ID", "thread-1")];
    let who = repo.ok(&["whoami", "--json"], &nested);
    assert_eq!(who["data"]["whoami"]["tool"], Value::Null);
    assert_eq!(who["data"]["whoami"]["caller"]["ambiguous"], true);

    let managed = [
        CLAUDE,
        ("RALLY_TOOL_ID", "codex:w"),
        ("RALLY_SESSION_ID", "w"),
    ];
    let who = repo.ok(&["whoami", "--json"], &managed);
    assert_eq!(who["data"]["whoami"]["tool"], "codex:w");
}

#[test]
fn an_agent_owns_and_can_release_the_claim_its_hook_took() {
    let repo = Repo::new("release");
    repo.ok(&["enter", "--json"], &[CLAUDE]);
    repo.ok(&["ack", "--json"], &[CLAUDE]);
    repo.hook(&[]);

    let room = repo.ok(&["room", "--json"], &[]);
    let claims = room["data"]["room"]["active_claims"].as_array().unwrap();
    assert_eq!(claims.len(), 1, "{room}");
    assert_eq!(claims[0]["tool"], format!("claude_code:{SID}"));
    let id = claims[0]["event_id"].as_str().unwrap();

    // What a Git hook would run: no --tool, only the inherited environment.
    let gate = [
        "check",
        "coordination",
        "--changed",
        "a.txt",
        "--strict",
        "--json",
    ];
    assert_eq!(repo.ok(&gate, &[CLAUDE])["data"]["check"]["pass"], true);
    let other = [("CODEX_THREAD_ID", "thread-1")];
    assert_eq!(repo.run(&gate, &other).status.code(), Some(4));

    repo.ok(
        &["say", "release", "--ref", id, "--subject", "done", "--json"],
        &[CLAUDE],
    );
    let room = repo.ok(&["room", "--json"], &[]);
    assert_eq!(room["data"]["room"]["active_claims"], serde_json::json!([]));
}

#[test]
fn a_contradicting_name_is_reported_and_still_works() {
    let repo = Repo::new("mismatch");
    let args = ["enter", "--tool", "claude_code:helper", "--json"];
    let output = repo.run(&args, &[CLAUDE]);
    assert!(output.status.success());
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    let warning = &body["data"]["caller_identity_warning"];
    assert_eq!(warning["session_tool"], format!("claude_code:{SID}"));
    assert_eq!(warning["used_tool"], "claude_code:helper");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("in Rally"));

    let quiet = repo.ok(&args, &[]);
    assert!(quiet["data"]["caller_identity_warning"].is_null());
}

#[test]
fn a_missing_id_says_why_rally_could_not_fill_it_in() {
    let repo = Repo::new("missing");
    let none = repo.run(&["next", "--json"], &[]);
    assert!(!none.status.success());
    assert!(String::from_utf8_lossy(&none.stderr).contains("no agent session"));
    let both = [CLAUDE, ("CODEX_THREAD_ID", "thread-1")];
    let many = repo.run(&["next", "--json"], &both);
    let text = String::from_utf8_lossy(&many.stderr).into_owned();
    assert!(
        text.contains("more than one") && text.contains("codex:thread-1"),
        "{text}"
    );
}

#[test]
fn liveness_never_takes_the_caller_as_its_target_in_any_flag_order() {
    let repo = Repo::new("liveness");
    for args in [
        ["check", "liveness", "--enforce", "--actor", "me", "--json"],
        ["check", "--enforce", "liveness", "--actor", "me", "--json"],
        ["check", "--enforce", "--actor", "me", "liveness", "--json"],
    ] {
        let output = repo.run(&args, &[CLAUDE]);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(error.contains("exact-target"), "{args:?}: {error}");
    }
    // The other phases still act as the caller when flags come first.
    let args = ["check", "--strict", "coordination", "--json"];
    let body: Value = serde_json::from_slice(&repo.run(&args, &[CLAUDE]).stdout).unwrap();
    assert_eq!(body["data"]["check"]["tool"], format!("claude_code:{SID}"));
}

#[test]
fn claims_refresh_and_authored_facts_name_the_caller() {
    let repo = Repo::new("authored");
    let args = ["claims-refresh", "--lane", "x", "--manifest", "missing"];
    let error = repo.run(&args, &[CLAUDE]);
    assert!(!String::from_utf8_lossy(&error.stderr).contains("--tool"));

    let mission = repo.ok(&["mission", "--set", "ship", "--json"], &[CLAUDE]);
    assert!(mission.to_string().contains(SID), "{mission}");

    // The subcommand may follow a flag, and an empty author is refused there too.
    let post = ["status", "--json", "post", "--state", "idle"];
    let posted = repo.ok(&post, &[CLAUDE]);
    assert!(posted.to_string().contains(SID), "{posted}");
    let empty = ["status", "--json", "post", "--tool=", "--state", "idle"];
    assert!(!repo.run(&empty, &[CLAUDE]).status.success());
}

#[test]
fn an_ambiguous_caller_cannot_pass_its_completion_check_as_nobody() {
    let repo = Repo::new("ambiguous");
    let nested = [CLAUDE, ("CODEX_THREAD_ID", "kid"), ("TMUX_PANE", "%4")];
    let output = repo.run(&["check", "before-complete", "--strict", "--json"], &nested);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(error.contains("codex:kid"), "{error}");
}

#[test]
fn claims_from_the_old_terminal_lease_can_still_be_released_after_upgrading() {
    let repo = Repo::new("upgrade");
    let tool = format!("claude_code:{SID}");
    let pane = ("TMUX_PANE", "%4");
    // Without a host session Rally derives the lease the old version used.
    let claim = [
        "say",
        "claim",
        "--tool",
        &tool,
        "--subject",
        "x",
        "--path",
        "a",
        "--json",
    ];
    let claim = repo.ok(&claim, &[pane]);
    let id = claim["data"]["say"]["fact"]["event_id"].as_str().unwrap();
    let release = [
        "say",
        "release",
        "--tool",
        &tool,
        "--ref",
        id,
        "--subject",
        "done",
        "--json",
    ];
    assert!(!repo.run(&release, &[pane, CLAUDE]).status.success());
    repo.ok(&release, &[pane]);
}

#[test]
fn naming_yourself_among_several_sessions_uses_that_sessions_lease() {
    let repo = Repo::new("nested");
    let nested = [CLAUDE, ("CODEX_THREAD_ID", "kid"), ("TMUX_PANE", "%4")];
    let who = repo.ok(&["whoami", "--tool", "codex:kid", "--json"], &nested);
    let identity = &who["data"]["whoami"]["session_identity"];
    assert_eq!(identity["session_id"], "sess:parent:kid#live");
    // A launcher's Antigravity session must not take over the named session.
    let outer = [
        ("ANTIGRAVITY_CONVERSATION_ID", "outer"),
        ("CODEX_THREAD_ID", "kid"),
    ];
    let who = repo.ok(&["whoami", "--tool", "codex:kid", "--json"], &outer);
    let identity = &who["data"]["whoami"]["session_identity"];
    assert_eq!(identity["session_id"], "sess:parent:kid#live");
    let who = repo.ok(&["whoami", "--tool", "codex:other", "--json"], &nested);
    let identity = &who["data"]["whoami"]["session_identity"];
    assert_ne!(identity["session_id"], "sess:parent:kid#live");
}

#[test]
fn an_empty_tool_is_refused_and_names_the_way_out() {
    let repo = Repo::new("empty");
    let output = repo.run(&["next", "--audit", "--tool=", "--json"], &[CLAUDE]);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        error.contains("--tool is empty") && error.contains(SID),
        "{error}"
    );
}

#[test]
fn an_id_that_looks_like_an_option_cannot_skip_the_check() {
    let repo = Repo::new("option-id");
    let odd = [("RALLY_TOOL_ID", "--help"), ("RALLY_SESSION_ID", "s1")];
    let args = ["check", "before-complete", "--strict", "--json"];
    let output = repo.run(&args, &odd);
    let body: Value = serde_json::from_slice(&output.stdout).expect("a check result, not help");
    assert_eq!(body["data"]["check"]["tool"], "--help");
}
