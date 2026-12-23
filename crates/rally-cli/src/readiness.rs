// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Read-only startup checks. A visible composer is a hint, never proof that
//! the agent received a prompt. Only a correlated response establishes that.
use crate::backends::{BackendRunner, ManagedSession};
use schemars::JsonSchema;
use serde::Serialize;
use std::time::Duration;

#[derive(Clone, Copy, JsonSchema, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    PromptVisible,
    Blocked,
    Unverified,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct Readiness {
    pub(crate) state: State,
    pub(crate) reason: &'static str,
}

const UNKNOWN: Readiness = Readiness {
    state: State::Unverified,
    reason: "No confirmed idle prompt. Inspect the pane before sending work.",
};

impl Readiness {
    // Keep unknown third-party adapters on their existing transport contract.
    // A known dialog always takes precedence, even on a custom host.
    pub(crate) fn refusal(&self, session: &ManagedSession) -> Option<&'static str> {
        match self.state {
            State::Blocked => Some(self.reason),
            State::Unverified if requires_idle(session) => Some(self.reason),
            _ => None,
        }
    }
}

fn requires_idle(session: &ManagedSession) -> bool {
    session.backend == "tmux"
        && !session.daemon_registered
        && matches!(
            session.agent.as_str(),
            "codex" | "claude" | "claude_code" | "cursor"
        )
}

fn classify(agent: &str, screen: &str) -> Readiness {
    // Inspect only the visible input area, not scrollback. Do not put
    // captured terminal content (possibly private) in a response or ledger.
    for line in screen.trim_end().lines().rev().take(10) {
        let line = line.to_ascii_lowercase();
        if line.contains("trust and continue")
            || line.contains("trust this folder")
            || line.contains("trust the files in this folder")
            || line.contains("only if you trust these files")
        {
            return Readiness {
                state: State::Blocked,
                reason: "Folder trust needs the operator's decision. Review the pane before sending work.",
            };
        }
        if line.contains("update now") || line.contains("skip until next version") {
            return Readiness {
                state: State::Blocked,
                reason: "An update needs the operator's decision. Review the pane before sending work.",
            };
        }
    }
    if crate::retry_input_idle(agent, screen) {
        return Readiness {
            state: State::PromptVisible,
            reason: "Idle prompt visible. Check the receiver's acknowledgement after sending.",
        };
    }
    UNKNOWN
}

pub(crate) fn inspect(runner: &BackendRunner, session: &ManagedSession, target: &str) -> Readiness {
    let screen = if session.daemon_registered {
        // The registered daemon owns input even for adopted tmux panes.
        runner
            .ptyd_socket()
            .zip(session.daemon_pane.as_deref())
            .and_then(|(socket, pane)| crate::daemon_client::read_agent(socket, pane, 24).ok())
    } else {
        runner
            .capture(target, if session.backend == "tmux" { 0 } else { 24 })
            .ok()
    };
    screen.map_or(UNKNOWN, |s| classify(&session.agent, &s))
}

// Session registration precedes the launcher's readiness result. A concurrent
// sender must also wait out the transient Codex startup composer.
pub(crate) fn before_write(
    runner: &BackendRunner,
    session: &ManagedSession,
    target: &str,
    room: Option<&crate::store::RoomStore>,
) -> Readiness {
    let first = inspect(runner, session, target);
    if first.state != State::PromptVisible || session.agent != "codex" || !requires_idle(session) {
        return first;
    }
    let settled = room
        .and_then(|room| room.active_session_fact(&session.session_id).ok().flatten())
        .and_then(|f| rally_time::parse(&f.created_at).ok())
        .is_some_and(|t| (rally_time::Timestamp::now_utc() - t).whole_seconds() >= 10);
    if settled {
        first
    } else {
        confirm_prompt(runner, session, target)
    }
}

fn confirm_prompt(runner: &BackendRunner, session: &ManagedSession, target: &str) -> Readiness {
    let settle = Duration::from_millis(1600);
    if crate::watchdog_remaining().is_some_and(|t| t < settle + Duration::from_millis(400)) {
        return UNKNOWN;
    }
    std::thread::sleep(settle);
    if runner.live_target(session).ok().as_deref() != Some(target) {
        return UNKNOWN;
    }
    inspect(runner, session, target)
}

pub(crate) fn after_launch(runner: &BackendRunner, session: &ManagedSession) -> Readiness {
    // Limit the startup wait to hosts with a recognized idle composer.
    // Never type a newline, nonce, or connection probe to discover readiness.
    for delay in [0, 100, 250, 500, 750] {
        if crate::watchdog_remaining().is_some_and(|t| t < Duration::from_millis(delay + 400)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(delay));
        let Ok(target) = runner.live_target(session) else {
            break;
        };
        let observation = inspect(runner, session, &target);
        if observation.state == State::PromptVisible && session.agent == "codex" {
            // Codex paints its idle placeholder while it loads settings,
            // before replacing it with the folder trust decision. A single
            // frame from that splash screen must not enable delegation.
            return confirm_prompt(runner, session, &target);
        }
        if observation.state != State::Unverified || !requires_idle(session) {
            return observation;
        }
    }
    UNKNOWN
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_startup_dialog_overrides_any_prompt_in_the_transcript() {
        for prompt in [
            "› 1. Trust and continue",
            "❯ 1. Yes, I trust this folder",
            "1. Update now",
        ] {
            let screen = format!("› Ask Codex to do anything\n{prompt}\nEnter to confirm");
            assert_eq!(classify("codex", &screen).state, State::Blocked);
        }
    }

    #[test]
    fn startup_drafts_and_busy_prompts_are_unverified() {
        for screen in [
            "",
            "Welcome",
            "› existing draft",
            "› Ask Codex to do anything\nesc to interrupt",
        ] {
            assert_eq!(classify("codex", screen).state, State::Unverified);
        }
        assert_eq!(
            classify("codex", "› Ask Codex to do anything").state,
            State::PromptVisible
        );
        assert_eq!(classify("claude", "❯ ").state, State::PromptVisible);
    }
}
