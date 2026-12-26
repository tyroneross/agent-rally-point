// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0
//
//! The ONE way an integration test spawns the `rally` binary.
//!
//! # Why this module exists
//!
//! `DEFAULT_WATCHDOG_TIMEOUT_MS` (`crates/rally-cli/src/lib.rs`) is 3000ms.
//! That value is CORRECT for production: rally is invoked synchronously from
//! agent write-hooks, and an unbounded hook can wedge a session (2026-05-30,
//! four `before-write` hooks in uninterruptible kernel wait for 7h45m). It is
//! not being changed here and must not be changed for tests.
//!
//! It is the wrong value for a test-spawned command. An integration test
//! starts real daemon children, does real filesystem work, and runs on a
//! machine that may be compiling Rust in four other lanes. Three seconds of
//! wall clock is a coin flip there, not a bound.
//!
//! Before this module existed there was no place to say so. Every test file
//! built its own `Command::new(env!("CARGO_BIN_EXE_rally"))`, so the only way
//! to correct the budget was per file, by remembering to. Fifteen files
//! remembered and carry `--timeout-ms` / `RALLY_HOOK_TIMEOUT_MS` workarounds;
//! `referenced_handoff_targeting.rs` did not, and it is the file that flaked
//! (measured 1 failing run in 20 in isolation, 2 of 8 full-suite runs).
//! Knowledge that spreads by copy-paste stops at the first file that does not
//! copy. This module is that knowledge as a mechanism instead.
//!
//! # Contract
//!
//! Every integration test spawns rally through [`rally_command`]. A test that
//! calls `Command::new(env!("CARGO_BIN_EXE_rally"))` directly silently
//! inherits the production budget again; `scripts/lint_sibling_asymmetry.py`
//! flags that omission.

use std::process::Command;

/// Wall-clock watchdog budget for a test-spawned `rally` invocation, in ms.
///
/// Sized against two failure modes, not against a benchmark:
///
/// * **Too low** and ordinary scheduling latency turns a passing test red.
/// * **Too high** and a genuinely wedged command hangs the suite instead of
///   failing it. 30s is still a bound a human will wait through.
///
/// # This budget does NOT make the suite green, and must not be raised
///
/// Measured 2026-08-31, unsandboxed, on an otherwise-quiet machine: 20
/// isolation runs of `referenced_handoff_targeting` at this 30s budget
/// produced 1 failure, the same 1-in-20 rate measured before the budget
/// moved off the 3000ms production default. The failing run took 33.26s
/// against a 5-7s norm, and the envelope was
/// `watchdog-timeout-uncommitted-mutation` at `timeout_ms: 30000`.
/// `attribution.rs` blew its own 20s budget the same way in the same
/// session.
///
/// Three seconds is plausibly scheduling jitter. Thirty is not. So a
/// second, product-side cause sits underneath the missing-choke-point one:
/// a mutating command occasionally stalls for tens of seconds before its
/// durable append commits. That is tracked as
/// `AGEN-RALLY-CLI-DURABILITY-m1dn22wz37g8c73m747d3`, and raising this
/// number again would only widen the window it hides in. Fifteen files
/// already tried that one call site at a time.
///
/// Must stay inside `MIN_WATCHDOG_TIMEOUT_MS..=MAX_WATCHDOG_TIMEOUT_MS`
/// (100..60_000) or the CLI clamps it and this constant stops meaning what
/// it says. `budget_is_inside_the_cli_clamp_band` asserts that.
pub const TEST_WATCHDOG_TIMEOUT_MS: u64 = 30_000;

/// Path to the `rally` binary under test.
pub fn rally_bin() -> &'static str {
    env!("CARGO_BIN_EXE_rally")
}

/// Build a `rally` [`Command`] carrying the test watchdog budget.
///
/// This is the choke point. Callers still set their own cwd, `HOME`, env and
/// args; the budget is the one thing they no longer get to forget.
///
/// The budget travels as `RALLY_HOOK_TIMEOUT_MS` rather than `--timeout-ms`
/// so it applies to every invocation without the caller having to thread a
/// flag through an arg slice it builds elsewhere.
pub fn rally_command() -> Command {
    let mut cmd = Command::new(rally_bin());
    cmd.env(
        "RALLY_HOOK_TIMEOUT_MS",
        TEST_WATCHDOG_TIMEOUT_MS.to_string(),
    );
    // Rally names the caller from these. An agent running the suite must get
    // the results CI gets, so a test that wants one sets it itself.
    for key in [
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_SESSION_ID",
        "CODEX_SESSION_ID",
        "CODEX_THREAD_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
        "RALLY_TOOL_ID",
        "RALLY_AGENT_ID",
        "RALLY_SESSION_ID",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

/// Build a `rally` [`Command`] with NO watchdog override.
///
/// `resolve_watchdog_timeout` lets an explicit override win for EVERY command
/// and clamps it to 60s. That is correct for ordinary verbs and wrong for the
/// two whose own budget must be allowed to exceed the hook band:
///
/// * `inject --timeout-seconds N` for N above ~55, which sizes its watchdog
///   from the ACK wait plus headroom.
/// * A test that is deliberately exercising the production default itself
///   (`watchdog_timeout.rs` and its siblings — there the watchdog IS the
///   subject under test, and an ambient override would erase the thing being
///   measured).
///
/// Reach for [`rally_command`] unless you are one of those. If you are, say
/// which in a comment at the call site.
pub fn rally_command_unbudgeted() -> Command {
    Command::new(rally_bin())
}

/// Is a daemon actually serving this room, judged from `rally daemon status
/// --json` output?
///
/// # The gate this replaces
///
/// `rally daemon status` reports a room with no daemon in it as
/// `{"ok": true, "data": {"daemon": {"live": false, "note": "not running"}}}`
/// and exits 0 — correctly, since failing to find a daemon is not a command
/// failure. So a readiness loop written as
/// `run(["daemon","status","--json"]).status.success()` returns on its FIRST
/// poll, before the daemon has taken the owner lock, bound a socket, or opened
/// the store.
///
/// Two things follow, and both were observed:
///
/// * A test that meant to exercise ROUTED mode instead races the startup
///   window. Measured on an idle machine: the gate returned at ~50ms while the
///   daemon first answered at ~230ms, and a mutating command issued in between
///   completed in ~110ms — through the DIRECT path, which is the mode the test
///   was trying not to be in.
/// * Commands issued inside that window can get neither route: the daemon
///   already holds the owner lock EX, so the daemon-exclusion SH try is
///   refused, while its socket is bound but not yet answering, so every
///   identity probe pays the full 3s probe timeout
///   (AGEN-RALLY-CLI-DURABILITY-m1dn22wz37g8c73m747d3).
///
/// Checking `data.daemon.live` asks the question the caller means. Keeping the
/// predicate here rather than in each test file is the same argument as
/// [`rally_command`]: a rule every file must remember to apply stops at the
/// first file that does not.
#[allow(dead_code)]
pub fn daemon_is_live(status_stdout: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(status_stdout)
        .ok()
        .and_then(|body| {
            body.pointer("/data/daemon/live")
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `daemon_is_live` must reject the shape that fooled the old readiness
    /// gate: a successful `daemon status` reporting no daemon.
    #[test]
    fn not_running_is_not_live() {
        let not_running = br#"{"ok":true,"data":{"daemon":{"live":false,"note":"not running"}}}"#;
        let serving = br#"{"ok":true,"data":{"daemon":{"live":true,"pid":123}}}"#;
        assert!(!daemon_is_live(not_running));
        assert!(daemon_is_live(serving));
        assert!(!daemon_is_live(b"not json"));
        assert!(!daemon_is_live(b""));
    }

    /// The CLI clamps an out-of-band override into `100..=60_000`
    /// (`MIN_WATCHDOG_TIMEOUT_MS`/`MAX_WATCHDOG_TIMEOUT_MS`). A budget outside
    /// that band would be silently rewritten, so this constant would no longer
    /// describe what tests actually run under.
    #[test]
    fn budget_is_inside_the_cli_clamp_band() {
        assert!(
            (100..=60_000).contains(&TEST_WATCHDOG_TIMEOUT_MS),
            "TEST_WATCHDOG_TIMEOUT_MS={TEST_WATCHDOG_TIMEOUT_MS} is outside the CLI clamp band \
             100..=60000 and would be silently rewritten"
        );
    }

    /// The whole point is that tests do not run at the production budget.
    #[test]
    fn budget_is_not_the_production_default() {
        assert_ne!(
            TEST_WATCHDOG_TIMEOUT_MS, 3000,
            "test budget must differ from DEFAULT_WATCHDOG_TIMEOUT_MS; if it does not, \
             this module is ceremony and the flake is back"
        );
    }

    #[test]
    fn budgeted_command_carries_the_override_and_unbudgeted_does_not() {
        let budgeted = rally_command();
        let carried = budgeted
            .get_envs()
            .find(|(k, _)| *k == "RALLY_HOOK_TIMEOUT_MS")
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().to_string());
        assert_eq!(carried.as_deref(), Some("30000"));

        let unbudgeted = rally_command_unbudgeted();
        assert!(
            unbudgeted
                .get_envs()
                .all(|(k, _)| k != "RALLY_HOOK_TIMEOUT_MS"),
            "rally_command_unbudgeted must not set a budget"
        );
    }
}
