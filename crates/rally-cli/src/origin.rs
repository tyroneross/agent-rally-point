// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Who is at the keyboard for this `rally` process: the operator, or an agent.
//!
//! The answer comes from the process itself, never from what the caller says.
//! It fails closed: a process counts as the operator only when its input is a
//! terminal and no agent-host marker is in its environment. Everything else is
//! an agent, including scripts and pipes.
//!
//! Rally writes the result where a reader could otherwise mistake agent text
//! for the user's own: as a reserved `origin:` evidence entry on every
//! decision fact, and as a fixed frame on lines `rally pty-stream` types into
//! a terminal pane.
//!
//! LIMIT. This is a deterministic label, not a security boundary. Agents and
//! the operator run under one OS account, so a process that strips its own
//! environment and allocates a terminal can pass as the operator. It stops
//! mislabeling by default and by mistake; it does not stop a deliberate forgery
//! (see docs/security/TRUST-MODEL.md).

use std::io::IsTerminal;

/// Environment variables that mean an agent, not a person, runs this process.
/// The two `RALLY_*` names are exported by `rally run` into every session it
/// launches, so an agent started through Rally is recognised whatever its
/// host, model or terminal multiplexer. `CLAUDE*` and `CODEX*` names are the
/// ones the coordination hook already reads; `ANTIGRAVITY_CONVERSATION_ID` is
/// read by the Antigravity adapter.
pub const AGENT_MARKERS: [&str; 8] = [
    "RALLY_MANAGED_SESSION_MODE",
    "RALLY_AGENT_ID",
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_SESSION_ID",
    "CODEX_SESSION_ID",
    "CODEX_COMPANION_SESSION_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
];

/// Reserved evidence prefix. Rally writes it; a caller may not.
pub const EVIDENCE_PREFIX: &str = "origin:";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Origin {
    /// A person typing at a terminal, with no agent host around the process.
    Operator,
    /// An agent or other unattended process. Carries the deciding signal: an
    /// environment marker name, or `no-terminal`.
    Agent(String),
}

impl Origin {
    pub fn is_agent(&self) -> bool {
        matches!(self, Self::Agent(_))
    }

    /// The reserved evidence entry for this origin.
    pub fn evidence(&self) -> String {
        match self {
            Self::Operator => format!("{EVIDENCE_PREFIX}operator signal=terminal"),
            Self::Agent(signal) => format!("{EVIDENCE_PREFIX}agent signal={signal}"),
        }
    }
}

/// Classify from an environment lookup and whether stdin is a terminal.
pub fn classify(env: impl Fn(&str) -> Option<String>, stdin_is_terminal: bool) -> Origin {
    for marker in AGENT_MARKERS {
        if env(marker).is_some_and(|value| !value.is_empty()) {
            return Origin::Agent(marker.to_string());
        }
    }
    if stdin_is_terminal {
        Origin::Operator
    } else {
        Origin::Agent("no-terminal".to_string())
    }
}

/// Origin of the running process.
pub fn current() -> Origin {
    classify(
        |name| std::env::var(name).ok(),
        std::io::stdin().is_terminal(),
    )
}

/// `Some(true)` for an agent stamp, `Some(false)` for an operator stamp,
/// `None` when the evidence carries no stamp (facts older than this feature).
pub fn stamped_agent(evidence: &[String]) -> Option<bool> {
    evidence
        .iter()
        .rev()
        .find_map(|entry| entry.strip_prefix(EVIDENCE_PREFIX))
        .map(|rest| !rest.starts_with("operator"))
}

/// Prefix for a line an agent types into a terminal pane through Rally. A
/// reader of that pane sees who typed it before the text itself.
pub fn terminal_frame(origin: &Origin) -> Option<String> {
    match origin {
        Origin::Operator => None,
        Origin::Agent(signal) => Some(format!(
            "[RALLY AGENT INPUT | typed-by=agent-process | signal={signal} | not typed by the user] "
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn only_a_terminal_without_agent_markers_is_the_operator() {
        assert_eq!(classify(env_of(&[]), true), Origin::Operator);
        assert_eq!(
            classify(env_of(&[]), false),
            Origin::Agent("no-terminal".into())
        );
        // A marker wins even when the agent has a terminal of its own.
        for marker in AGENT_MARKERS {
            assert_eq!(
                classify(env_of(&[(marker, "1")]), true),
                Origin::Agent(marker.to_string())
            );
        }
        // An empty marker is not a marker.
        assert_eq!(
            classify(env_of(&[("CLAUDECODE", "")]), true),
            Origin::Operator
        );
    }

    #[test]
    fn stamps_round_trip_and_the_last_stamp_wins() {
        let agent = Origin::Agent("CLAUDECODE".into());
        assert_eq!(stamped_agent(&[agent.evidence()]), Some(true));
        assert_eq!(stamped_agent(&[Origin::Operator.evidence()]), Some(false));
        assert_eq!(stamped_agent(&["docs/plan.md".to_string()]), None);
        assert_eq!(
            stamped_agent(&[Origin::Operator.evidence(), agent.evidence()]),
            Some(true)
        );
        assert!(terminal_frame(&Origin::Operator).is_none());
        assert!(
            terminal_frame(&agent)
                .unwrap()
                .starts_with("[RALLY AGENT INPUT | typed-by=agent-process | signal=CLAUDECODE")
        );
    }
}
