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

use crate::cli::{
    BacklogSubcommand, CliCommand, CliParse, LeadSubcommand, SessionLifecycleSubcommand,
    StatusSubcommand, parse_cli,
};
use crate::hook_runtime;
use crate::output::Output;
use serde::Serialize;
use serde_json::json;

/// Host family, then its session variables in order of preference. Codex sets
/// both of its variables itself, so a nested Codex never keeps its launcher's.
/// They differ only in a subagent: the thread is the subagent, the session is
/// its parent. Hook envelopes carry the parent's session id there, so the
/// session is read first and shell and hook agree (observed on codex 0.180).
const HOST_SESSION_VARS: [(&str, &[&str]); 3] = [
    (
        "claude_code",
        &["CLAUDE_CODE_SESSION_ID", "CLAUDE_SESSION_ID"],
    ),
    ("codex", &["CODEX_SESSION_ID", "CODEX_THREAD_ID"]),
    ("antigravity", &["ANTIGRAVITY_CONVERSATION_ID"]),
];

/// Variables that name the launcher and must not reach an agent it launches:
/// its session ids, the process it is observed by, and the token that closes
/// its lease. `CODEX_COMPANION_SESSION_ID` is the Codex plugin's copy of the
/// Claude session id, so it never names a Codex session.
pub(crate) const INHERITED_SESSION_VARS: [&str; 9] = [
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_SESSION_ID",
    "CODEX_SESSION_ID",
    "CODEX_THREAD_ID",
    "CODEX_COMPANION_SESSION_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
    "ANTIGRAVITY_ROOT_CONVERSATION_ID",
    "RALLY_OBSERVER_PID",
    "RALLY_SESSION_CLOSE_TOKEN",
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

/// The session behind `tool`, when `tool` is an id this environment supports.
/// With several hosts present Rally cannot pick one, but once the agent names
/// itself the choice is made and its lease is known.
pub(crate) fn session_for(tool: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let caller = resolve(env);
    if caller.tool.as_deref() == Some(tool) {
        return caller.session;
    }
    if !caller.ambiguous {
        return None;
    }
    let at = caller.candidates.iter().position(|id| id == tool)?;
    host_sessions(env).into_iter().nth(at).map(|host| host.2)
}

fn host_sessions(
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<(&'static str, &'static str, String)> {
    HOST_SESSION_VARS
        .iter()
        .filter_map(|(family, vars)| {
            vars.iter().find_map(|var| {
                env(var)
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
                    .map(|session| (*family, *var, session))
            })
        })
        .collect()
}

pub(crate) fn resolve(env: &dyn Fn(&str) -> Option<String>) -> CallerIdentity {
    let get = |key: &str| {
        env(key)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let hosts = host_sessions(env);
    let named = |family: &str, session: &str| {
        hook_runtime::resolve_identity(family, None, session, env, 0).tool
    };

    // A launcher-assigned id wins, exactly as it does in the hook.
    if let Some(tool) = get("RALLY_TOOL_ID") {
        let family = tool.split(':').next().unwrap_or_default();
        let known = |name: &str| HOST_SESSION_VARS.iter().any(|(host, _)| *host == name);
        // A free-form name such as `reviewer:one` says nothing about the host,
        // so a sole host session is the one behind it.
        let session = get("RALLY_SESSION_ID").or_else(|| {
            hosts
                .iter()
                .find(|(host, _, _)| *host == family)
                .or_else(|| hosts.first().filter(|_| hosts.len() == 1 && !known(family)))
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
fn tool_means_caller(command: &CliCommand) -> bool {
    match command {
        CliCommand::Enter(_)
        | CliCommand::Say(_)
        | CliCommand::Next(_)
        | CliCommand::Inbox(_)
        | CliCommand::Ack(_)
        | CliCommand::Retract(_)
        | CliCommand::SelfExitCheck(_)
        | CliCommand::ClaimsRefresh(_)
        | CliCommand::RouteFindings(_) => true,
        CliCommand::Status(args) => matches!(args.subcommand, StatusSubcommand::Post(_)),
        CliCommand::Backlog(args) => !matches!(args.subcommand, BacklogSubcommand::List),
        CliCommand::Lead(args) => !matches!(args.subcommand, LeadSubcommand::Show),
        CliCommand::SessionLifecycle(args) => {
            matches!(args.subcommand, SessionLifecycleSubcommand::Close(_))
        }
        CliCommand::Routes(args) => args.probe.is_some(),
        // The compact view is the caller's own; the full room takes a filter.
        CliCommand::Room(args) => args.compact,
        // With an envelope flag, `--tool` is the agent the envelope is for.
        CliCommand::Mission(args) => {
            args.set.is_some() && args.may.is_none() && args.must_check.is_none()
        }
        // Under `liveness`, `--tool` is the agent to act on.
        CliCommand::Check(args) => matches!(
            args.phase.as_str(),
            "before-write" | "before-complete" | "coordination"
        ),
        // `inject` is left out on purpose. A sender Rally can name must hold
        // the lead seat and an unnamed one need not, so filling the name in
        // would start refusing messages that are delivered today.
        _ => false,
    }
}

/// `args` with `--tool <tool>` added after everything the user typed, but
/// ahead of a `--` separator.
fn with_tool(args: &[String], tool: &str) -> Vec<String> {
    let at = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    let mut filled = args.to_vec();
    // One argument, so an id that looks like an option stays a value.
    filled.insert(at, format!("--tool={tool}"));
    filled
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
    /// Why the command must not run at all.
    pub(crate) refused: Option<String>,
    unresolved: Option<String>,
    mismatch: Option<(String, String)>,
}

/// The parser decides which command this is, because subcommands and phases may
/// follow flags. A missing `--tool` can itself be the parse error, so a stand-in
/// takes its place for that question only.
pub(crate) fn prepare(args: &[String], env: &dyn Fn(&str) -> Option<String>) -> CallerNote {
    let mut note = CallerNote::default();
    let given = given_tools(args);
    let probe = if given.is_empty() {
        with_tool(args, "caller")
    } else {
        args.to_vec()
    };
    match parse_cli(&probe) {
        Ok(CliParse::Command(command)) if tool_means_caller(&command) => {}
        _ => return note,
    }
    let caller = resolve(env);
    // `--tool "$TOOL"` with TOOL unset. Recording facts under no name would
    // leave claims nobody can release.
    if given.iter().any(|tool| tool.trim().is_empty()) {
        let hint = match &caller.tool {
            Some(own) => format!("leave --tool out to act as {own}"),
            None => caller.unresolved_reason(),
        };
        note.refused = Some(format!("--tool is empty; {hint}"));
        return note;
    }
    if given.is_empty() {
        match caller.tool {
            Some(tool) => note.args = Some(with_tool(args, &tool)),
            // Acting as nobody would check nothing and sign facts "unknown".
            None if caller.ambiguous => note.refused = Some(caller.unresolved_reason()),
            None => note.unresolved = Some(caller.unresolved_reason()),
        }
        return note;
    }
    // Reading several inboxes, or another agent's, is a deliberate choice.
    if args[0] != "inbox"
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
            "claims-refresh --lane x --manifest m",
            "route-findings --file f --verified",
            "mission --set x",
            "lead relinquish",
            "retract claim-1 --reason x",
            "status post --state idle",
            "status --json post --state idle",
            "lead --json relinquish",
            "backlog --json done --id x",
            "check --strict coordination",
            "routes --probe peer",
            "room --compact",
            "session close",
            "ack",
        ] {
            let args = prepare(&argv(line), &env(&me)).args.expect(line);
            assert_eq!(given_tools(&args), ["claude_code:aaa"], "{line}");
            assert!(parse_cli(&args).is_ok(), "{line} does not parse");
        }
        for line in [
            "recent --json",
            "room --json",
            "routes --json",
            "status read",
            "check liveness",
            "mission --may x",
            "mission --set x --may y",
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
    fn a_contradicting_id_warns_against_the_id_rally_resolved() {
        let line = argv("say claim --tool codex --path a");
        let own = ("CLAUDE_CODE_SESSION_ID", "aaa");
        assert_eq!(
            prepare(&line, &env(&[own])).mismatch,
            Some(("claude_code:aaa".into(), "codex".into()))
        );
        // A launcher-assigned name is the worker's own, not a contradiction.
        let managed = [own, ("RALLY_TOOL_ID", "codex")];
        assert_eq!(prepare(&line, &env(&managed)).mismatch, None);
        let helper = [own, ("RALLY_AGENT_ID", "helper")];
        assert_eq!(
            prepare(&line, &env(&helper)).mismatch,
            Some(("claude_code:helper".into(), "codex".into()))
        );
        let same = argv("say claim --tool=claude_code:aaa --path a");
        assert_eq!(prepare(&same, &env(&[own])).mismatch, None);
    }

    #[test]
    fn an_ambiguous_caller_is_refused_instead_of_acting_as_nobody() {
        let both = [
            ("CLAUDE_CODE_SESSION_ID", "aaa"),
            ("CODEX_THREAD_ID", "bbb"),
        ];
        for line in ["check before-complete --strict", "mission --set x"] {
            let refused = prepare(&argv(line), &env(&both)).refused.expect(line);
            assert!(refused.contains("claude_code:aaa, codex:bbb"), "{refused}");
        }
        let read = prepare(&argv("room --json"), &env(&both));
        assert_eq!(read.refused, None);
    }

    #[test]
    fn a_free_form_assigned_name_keeps_the_sole_hosts_lease() {
        let codex = ("CODEX_SESSION_ID", "fresh");
        let session = |tool| resolve(&env(&[codex, ("RALLY_TOOL_ID", tool)])).session;
        assert_eq!(session("reviewer:one").as_deref(), Some("fresh"));
        assert_eq!(session("claude_code:other"), None);
    }

    #[test]
    fn a_codex_subagent_acts_as_its_parent_like_its_hook_does() {
        let caller = resolve(&env(&[
            ("CODEX_SESSION_ID", "parent"),
            ("CODEX_THREAD_ID", "child"),
        ]));
        assert_eq!(caller.tool.as_deref(), Some("codex:parent"));
    }

    #[test]
    fn naming_one_of_several_sessions_selects_its_lease() {
        let both = [
            ("CLAUDE_CODE_SESSION_ID", "aaa"),
            ("CODEX_THREAD_ID", "bbb"),
        ];
        let session = |tool| session_for(tool, &env(&both));
        assert_eq!(session("codex:bbb").as_deref(), Some("bbb"));
        assert_eq!(session("claude_code:aaa").as_deref(), Some("aaa"));
        assert_eq!(session("codex:other"), None);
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
