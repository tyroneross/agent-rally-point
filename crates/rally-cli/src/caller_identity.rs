// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Which agent session is running this command.
//!
//! The coordination hook learns the session from the host's event envelope and
//! names the agent `<host>:<session>`. A command typed in that agent's shell,
//! or run by a Git hook, has no envelope, only the environment. This module
//! answers from the environment and builds the id with the hook's own
//! [`hook_runtime::resolve_identity`], so both paths produce the same id and
//! the same session lease.
//!
//! LIMIT. Environment variables are inherited. An agent started by another
//! agent can carry the parent's session variable as well as its own. When more
//! than one host is present and Rally did not assign an id, the answer is
//! "ambiguous" and never a guess. This prevents mistakes; it does not
//! authenticate anyone (see docs/security/TRUST-MODEL.md).

use crate::hook_runtime;
use crate::output::Output;
use serde::Serialize;
use serde_json::json;

/// Host family, then its session variables in order of preference. Codex sets
/// both of its variables to the thread id in a main session. Its hook envelope
/// carries the session id, so that one is read first.
const HOST_SESSION_VARS: [(&str, &[&str]); 3] = [
    (
        "claude_code",
        &["CLAUDE_CODE_SESSION_ID", "CLAUDE_SESSION_ID"],
    ),
    ("codex", &["CODEX_SESSION_ID", "CODEX_THREAD_ID"]),
    ("antigravity", &["ANTIGRAVITY_CONVERSATION_ID"]),
];

/// Session variables a launched agent must not inherit from its launcher.
/// `CODEX_COMPANION_SESSION_ID` is the Codex plugin's copy of the Claude
/// session id, so it never names a Codex session.
pub(crate) const INHERITED_SESSION_VARS: [&str; 7] = [
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_SESSION_ID",
    "CODEX_SESSION_ID",
    "CODEX_THREAD_ID",
    "CODEX_COMPANION_SESSION_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
    "ANTIGRAVITY_ROOT_CONVERSATION_ID",
];

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub(crate) struct CallerIdentity {
    /// The caller's Rally id, or null when unknown or ambiguous.
    pub(crate) tool: Option<String>,
    /// The raw session id behind the lease, when one is known.
    pub(crate) session: Option<String>,
    /// The environment variable that decided the id, or `none`.
    pub(crate) source: String,
    /// More than one host session is present and nothing says which is ours.
    pub(crate) ambiguous: bool,
    /// Every id the environment could support when `ambiguous` is true.
    pub(crate) candidates: Vec<String>,
}

impl CallerIdentity {
    fn unresolved_reason(&self) -> String {
        if self.ambiguous {
            format!(
                "Rally found more than one agent session in this environment ({}); pass --tool with your own id",
                self.candidates.join(", ")
            )
        } else {
            "Rally found no agent session in this environment; pass --tool <host>:<session>"
                .to_string()
        }
    }
}

pub(crate) fn from_env() -> CallerIdentity {
    resolve(&|key| std::env::var(key).ok())
}

pub(crate) fn resolve(env: &dyn Fn(&str) -> Option<String>) -> CallerIdentity {
    let get = |key: &str| {
        env(key)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let hosts: Vec<(&str, &str, String)> = HOST_SESSION_VARS
        .iter()
        .filter_map(|(family, vars)| {
            vars.iter()
                .find_map(|var| get(var).map(|session| (*family, *var, session)))
        })
        .collect();
    let named = |family: &str, session: &str| {
        hook_runtime::resolve_identity(family, None, session, env, 0).tool
    };

    // A launcher-assigned id wins, exactly as it does in the hook.
    if let Some(tool) = get("RALLY_TOOL_ID") {
        let family = tool.split(':').next().unwrap_or_default();
        let session = get("RALLY_SESSION_ID").or_else(|| {
            hosts
                .iter()
                .find(|(host, _, session)| *host == family && named(host, session) == tool)
                .map(|(_, _, session)| session.clone())
        });
        return CallerIdentity {
            tool: Some(tool),
            session,
            source: "RALLY_TOOL_ID".to_string(),
            ..CallerIdentity::default()
        };
    }
    match hosts.as_slice() {
        [] => CallerIdentity {
            source: "none".to_string(),
            ..CallerIdentity::default()
        },
        [(family, var, session)] => CallerIdentity {
            tool: Some(named(family, session)),
            session: get("RALLY_SESSION_ID").or_else(|| Some(session.clone())),
            source: (*var).to_string(),
            ..CallerIdentity::default()
        },
        many => CallerIdentity {
            source: "none".to_string(),
            ambiguous: true,
            candidates: many
                .iter()
                .map(|(family, _, session)| named(family, session))
                .collect(),
            ..CallerIdentity::default()
        },
    }
}

/// Is `--tool` on this command the agent running it? On every other command it
/// is a filter, a target, or a child's new id, and leaving it out has a
/// meaning of its own, so Rally must not fill it in.
fn tool_means_caller(args: &[String]) -> bool {
    let word = |index: usize| args.get(index).map(String::as_str).unwrap_or_default();
    match word(0) {
        "enter" | "say" | "next" | "inbox" | "ack" | "retract" | "self-exit-check" => true,
        "status" => word(1) == "post",
        "claims" => word(1) == "refresh",
        "backlog" => matches!(word(1), "add" | "update" | "done"),
        "lead" => matches!(word(1), "handoff" | "assign" | "relinquish"),
        "check" => {
            word(1).starts_with('-')
                || matches!(
                    word(1),
                    "" | "before-write" | "before-complete" | "coordination"
                )
        }
        _ => false,
    }
}

fn given_tools(args: &[String]) -> Vec<&str> {
    args.iter()
        .enumerate()
        .filter_map(|(index, arg)| {
            if arg == "--tool" {
                Some(args.get(index + 1).map(String::as_str).unwrap_or_default())
            } else {
                arg.strip_prefix("--tool=")
            }
        })
        .collect()
}

/// What Rally concluded about the caller for one invocation.
#[derive(Debug, Default)]
pub(crate) struct CallerNote {
    /// Arguments with the caller's id filled in, when it was left out.
    pub(crate) args: Option<Vec<String>>,
    unresolved: Option<String>,
    mismatch: Option<(String, String)>,
}

pub(crate) fn prepare(args: &[String], env: &dyn Fn(&str) -> Option<String>) -> CallerNote {
    let mut note = CallerNote::default();
    if !tool_means_caller(args) || args.iter().any(|arg| arg == "--help" || arg == "-h") {
        return note;
    }
    let given = given_tools(args);
    let caller = resolve(env);
    if given.is_empty() {
        match caller.tool {
            Some(tool) => {
                let at = args
                    .iter()
                    .position(|arg| arg.starts_with('-'))
                    .unwrap_or(args.len());
                let mut filled = args.to_vec();
                filled.splice(at..at, ["--tool".to_string(), tool]);
                note.args = Some(filled);
            }
            None => note.unresolved = Some(caller.unresolved_reason()),
        }
        return note;
    }
    // Reading several inboxes, or another agent's, is a deliberate choice. An
    // assigned id means a launcher is in charge of names, so only a plain host
    // session is compared.
    let assigned = |key: &str| env(key).is_some_and(|value| !value.trim().is_empty());
    if args[0] != "inbox"
        && !assigned("RALLY_TOOL_ID")
        && !assigned("RALLY_AGENT_ID")
        && let (Some(own), [used]) = (caller.tool, given.as_slice())
        && own != *used
    {
        note.mismatch = Some((own, (*used).to_string()));
    }
    note
}

impl CallerNote {
    /// Say why Rally could not fill in `--tool` when that is what failed.
    pub(crate) fn explain(&self, message: String) -> String {
        match &self.unresolved {
            Some(reason) if message.contains("--tool") => format!("{message}. {reason}"),
            _ => message,
        }
    }

    /// Report a mismatch without failing the command. JSON callers get a
    /// field, so stdout stays one parseable document and stderr stays quiet.
    pub(crate) fn attach(&self, output: &mut Output, wants_json: bool) {
        let Some((own, used)) = &self.mismatch else {
            return;
        };
        let message = format!(
            "this session is {own} in Rally, but the command ran as {used}. Leave out --tool to act as yourself; keep it only if you chose that name on purpose"
        );
        if wants_json {
            if let Some(data) = output
                .body
                .get_mut("data")
                .and_then(|data| data.as_object_mut())
            {
                data.insert(
                    "caller_identity_warning".to_string(),
                    json!({"session_tool": own, "used_tool": used, "message": message}),
                );
            }
        } else {
            eprintln!("rally: {message}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.to_string())
        }
    }
    fn argv(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn shell_identity_equals_the_hook_identity_for_the_same_session() {
        for (family, var) in [
            ("claude_code", "CLAUDE_CODE_SESSION_ID"),
            ("codex", "CODEX_THREAD_ID"),
            ("antigravity", "ANTIGRAVITY_CONVERSATION_ID"),
        ] {
            let sid = "2160c6d3-D8af-4df8-b43e-09dab5da091c";
            let hook = hook_runtime::resolve_identity(family, None, sid, &|_| None, 7);
            let shell = resolve(&env(&[(var, sid)]));
            assert_eq!(shell.tool.as_deref(), Some(hook.tool.as_str()));
            assert_eq!(shell.session.as_deref(), Some(hook.session.as_str()));
            assert_eq!(shell.source, var);
        }
    }

    #[test]
    fn two_hosts_are_ambiguous_until_a_launcher_assigns_an_id() {
        let nested = [
            ("CLAUDE_CODE_SESSION_ID", "aaa"),
            ("CODEX_THREAD_ID", "bbb"),
        ];
        let caller = resolve(&env(&nested));
        assert_eq!(caller.tool, None);
        assert!(caller.ambiguous);
        assert_eq!(caller.candidates, ["claude_code:aaa", "codex:bbb"]);

        let mut managed = nested.to_vec();
        managed.extend([
            ("RALLY_TOOL_ID", "codex:worker-01"),
            ("RALLY_SESSION_ID", "codex-worker-01"),
        ]);
        let caller = resolve(&env(&managed));
        assert_eq!(caller.tool.as_deref(), Some("codex:worker-01"));
        assert_eq!(caller.session.as_deref(), Some("codex-worker-01"));
        assert!(!caller.ambiguous);
    }

    #[test]
    fn companion_id_alone_never_names_a_codex_session() {
        let caller = resolve(&env(&[("CODEX_COMPANION_SESSION_ID", "claude-session")]));
        assert_eq!(caller.tool, None);
        assert!(!caller.ambiguous);
    }

    #[test]
    fn only_commands_that_act_as_the_caller_are_filled_in() {
        let me = [("CLAUDE_CODE_SESSION_ID", "aaa")];
        for line in [
            "say claim --path a --json",
            "next --json",
            "inbox --json",
            "check before-write --path a",
            "check --path a",
            "status post --state idle",
            "backlog add --title x",
            "ack",
        ] {
            let args = prepare(&argv(line), &env(&me)).args.expect(line);
            assert_eq!(given_tools(&args), ["claude_code:aaa"], "{line}");
        }
        for line in [
            "recent --json",
            "room --json",
            "status read",
            "check liveness",
            "watch",
            "run codex --task x",
            "inject peer --text hi",
            "session current",
            "session ensure",
            "say claim --tool codex:x",
            "say --help",
        ] {
            assert!(prepare(&argv(line), &env(&me)).args.is_none(), "{line}");
        }
    }

    #[test]
    fn a_contradicting_id_warns_and_a_launched_worker_does_not() {
        let line = argv("say claim --tool codex --path a");
        let own = ("CLAUDE_CODE_SESSION_ID", "aaa");
        assert_eq!(
            prepare(&line, &env(&[own])).mismatch,
            Some(("claude_code:aaa".into(), "codex".into()))
        );
        let managed = [own, ("RALLY_TOOL_ID", "claude_code:w")];
        assert_eq!(prepare(&line, &env(&managed)).mismatch, None);
        let same = argv("say claim --tool=claude_code:aaa --path a");
        assert_eq!(prepare(&same, &env(&[own])).mismatch, None);
    }

    #[test]
    fn an_unresolved_caller_explains_the_missing_id() {
        let none = prepare(&argv("next"), &env(&[]));
        assert!(
            none.explain("expected --tool=TOOL".into())
                .contains("no agent session")
        );
        assert_eq!(none.explain("other".into()), "other");
    }
}
