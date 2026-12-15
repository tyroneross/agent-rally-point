// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! The contract a terminal program implements to plug into Rally.
//!
//! Three parts:
//!
//! - [`FramedInput`]: validated, framed text. Adapters accept nothing else.
//! - [`TerminalAdapter`]: one object-safe trait over ptyd, tmux, cmux, herdr
//!   and later programs.
//! - [`deliver_committed`]: writes the room ledger first, then calls the
//!   adapter once, then records what happened.
//!
//! The crate performs no I/O. Adapters and ledgers live in other crates.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod coordinator;
mod frame;
pub mod testing;

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use rally_protocol::adapter::AgentAdapterDescriptorV1;
use rally_protocol::delivery::{AdapterKind, DeliveryAttemptOutcome};
use serde::{Deserialize, Serialize};

pub use coordinator::{
    DeliveryReport, Directive, DirectiveLedger, LedgerError, WriteRefusal, deliver_committed,
};
pub use frame::{
    FRAME_MARKER, FrameError, FramedInput, InputOrigin, MAX_INPUT_BYTES, MAX_LABEL_BYTES,
    NEUTRALISED_MARKER,
};

/// One pane or session inside a terminal program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneRef {
    /// The adapter that owns the pane.
    pub adapter: AdapterKind,
    /// The adapter's own address for the pane, such as a tmux target.
    pub target: String,
    /// Identity facts the adapter checks before it writes, such as a session
    /// id or process start time.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub binding: BTreeMap<String, String>,
}

/// What a caller asks an adapter to start.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartSpec {
    /// Name for the new pane or session.
    pub name: String,
    /// Program and arguments to run. Never a shell string.
    pub argv: Vec<String>,
    /// Working directory, when the caller sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Environment variables added for the program.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// Result of [`TerminalAdapter::probe`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Availability {
    /// Whether the terminal program can take calls now.
    pub ready: bool,
    /// Version the program reported, when it reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Plain-language reason, shown to the person when `ready` is false.
    pub detail: String,
}

/// Whether a pane is running.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "detail")]
pub enum PaneLiveness {
    /// The adapter saw the pane running.
    Alive,
    /// The adapter saw that the pane is gone.
    Dead,
    /// The adapter could not tell; the string says why.
    Unknown(String),
}

/// One pane's liveness, as returned by [`TerminalAdapter::liveness`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneStatus {
    /// The pane the status describes.
    pub pane: PaneRef,
    /// What the adapter observed.
    pub liveness: PaneLiveness,
}

/// Why an adapter call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AdapterError {
    /// The terminal program is not installed, not running, or unreachable.
    Unavailable(String),
    /// The adapter does not offer this operation.
    Unsupported(String),
    /// The pane's identity no longer matches its [`PaneRef::binding`].
    IdentityMismatch(String),
    /// The terminal program refused the call.
    Refused(String),
    /// The transport to the terminal program failed.
    TransportFailed(String),
    /// The deadline passed.
    Timeout,
    /// The person at the pane typed more recently than
    /// [`WriteConditions::owner_idle`] allows. Nothing was written.
    OwnerActive,
    /// The pane's output position no longer equals
    /// [`WriteConditions::if_output_offset`]. Nothing was written.
    OutputMoved {
        /// The pane's output position when the adapter checked.
        current: u64,
    },
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(detail) => write!(f, "terminal unavailable: {detail}"),
            Self::Unsupported(detail) => write!(f, "operation unsupported: {detail}"),
            Self::IdentityMismatch(detail) => write!(f, "pane identity mismatch: {detail}"),
            Self::Refused(detail) => write!(f, "terminal refused the call: {detail}"),
            Self::TransportFailed(detail) => write!(f, "terminal transport failed: {detail}"),
            Self::Timeout => write!(f, "deadline passed"),
            Self::OwnerActive => write!(
                f,
                "the person at the pane is typing, so nothing was written"
            ),
            Self::OutputMoved { current } => write!(
                f,
                "the pane's output moved to position {current} since the sender looked, so nothing was written"
            ),
        }
    }
}

impl std::error::Error for AdapterError {}

/// What must hold at the pane for an injected write to go ahead.
///
/// A terminal host checks these at the moment it writes, so injected text
/// never lands in the middle of what a person is typing or under a screen the
/// sender has not seen. The default asks for nothing. An adapter that cannot
/// check conditions says so through
/// [`TerminalAdapter::supports_write_conditions`]; it never ignores them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteConditions {
    /// Write only if the person at the pane has not typed for at least this
    /// long. A failed check is [`AdapterError::OwnerActive`].
    pub owner_idle: Option<Duration>,
    /// Write only if the pane's output position still equals this value, the
    /// position the sender last read the screen at. A failed check is
    /// [`AdapterError::OutputMoved`].
    pub if_output_offset: Option<u64>,
}

impl WriteConditions {
    /// Whether no condition is set, so any adapter can carry the write.
    pub fn is_unconditional(&self) -> bool {
        self.owner_idle.is_none() && self.if_output_offset.is_none()
    }
}

/// Why [`TerminalAdapter::deliver`] failed, split by whether a retry is safe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteError {
    /// The adapter proved nothing reached the pane. A retry cannot duplicate.
    NotWritten(AdapterError),
    /// The adapter cannot tell whether the text reached the pane. A retry may
    /// type it twice.
    OutcomeUnknown(AdapterError),
}

impl WriteError {
    /// The adapter error behind either case.
    pub fn cause(&self) -> &AdapterError {
        match self {
            Self::NotWritten(cause) | Self::OutcomeUnknown(cause) => cause,
        }
    }
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotWritten(cause) => write!(f, "nothing was written: {cause}"),
            Self::OutcomeUnknown(cause) => write!(f, "write outcome unknown: {cause}"),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause())
    }
}

/// What an adapter observed after a write that did not fail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteEvidence {
    /// `TransportSent`, `TargetAcknowledged` or `Completed`. Any other value
    /// from a successful write is recorded as `OutcomeUnknown`.
    pub outcome: DeliveryAttemptOutcome,
    /// What the adapter saw, for the ledger.
    pub detail: String,
}

/// One step of an adapter's plan, for dry runs and diagnostics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PlanStep {
    /// A program the adapter would run, as an argument vector.
    Argv {
        /// Program and arguments.
        argv: Vec<String>,
    },
    /// A remote call the adapter would make.
    Rpc {
        /// Method name.
        method: String,
        /// Call parameters.
        params: serde_json::Value,
    },
}

/// An adapter call described as data, for [`TerminalAdapter::plan`].
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum Operation<'a> {
    /// See [`TerminalAdapter::probe`].
    Probe,
    /// See [`TerminalAdapter::start`].
    Start(&'a StartSpec),
    /// See [`TerminalAdapter::deliver`].
    Deliver {
        /// Target pane.
        pane: &'a PaneRef,
        /// Ledger sequence of the committed directive.
        seq: u64,
        /// Sealed input.
        input: &'a FramedInput,
    },
    /// See [`TerminalAdapter::capture`].
    Capture {
        /// Target pane.
        pane: &'a PaneRef,
        /// Trailing lines to read.
        lines: usize,
    },
    /// See [`TerminalAdapter::stop`].
    Stop(&'a PaneRef),
    /// See [`TerminalAdapter::liveness`].
    Liveness(&'a [PaneRef]),
}

/// A terminal program Rally can start panes in, write to, and read from.
///
/// Every call that touches the program takes a deadline and returns by it.
/// Implementations do not retry: the caller owns retry policy.
pub trait TerminalAdapter: Send + Sync {
    /// The adapter's declared identity, delivery grade and operations.
    fn descriptor(&self) -> &AgentAdapterDescriptorV1;

    /// Check whether the terminal program can take calls.
    fn probe(&self, deadline: Duration) -> Result<Availability, AdapterError>;

    /// Start a pane running `spec`.
    fn start(&self, spec: &StartSpec, deadline: Duration) -> Result<PaneRef, AdapterError>;

    /// Write `input` to `pane` once.
    ///
    /// `seq` is the ledger sequence of the directive that was committed before
    /// this call. Check the pane's binding before writing, and return
    /// [`WriteError::NotWritten`] only when nothing reached the pane.
    ///
    /// Check every set field of `conditions` in the same step as the write.
    /// When one fails, write nothing and return [`WriteError::NotWritten`]
    /// with [`AdapterError::OwnerActive`] or [`AdapterError::OutputMoved`].
    /// [`deliver_committed`] passes set conditions only to an adapter whose
    /// [`supports_write_conditions`](Self::supports_write_conditions) is true.
    fn deliver(
        &self,
        pane: &PaneRef,
        seq: u64,
        input: &FramedInput,
        conditions: &WriteConditions,
        deadline: Duration,
    ) -> Result<WriteEvidence, WriteError>;

    /// Whether [`deliver`](Self::deliver) checks [`WriteConditions`] in the
    /// same step as the write. Defaults to false; return true only when the
    /// terminal program enforces both conditions itself.
    fn supports_write_conditions(&self) -> bool {
        false
    }

    /// Read the last `lines` lines of the pane's output.
    fn capture(
        &self,
        pane: &PaneRef,
        lines: usize,
        deadline: Duration,
    ) -> Result<String, AdapterError>;

    /// Stop exactly this pane.
    fn stop(&self, pane: &PaneRef, deadline: Duration) -> Result<(), AdapterError>;

    /// Report each pane's liveness, in the order given. A pane the adapter
    /// cannot check is [`PaneLiveness::Unknown`], never omitted.
    fn liveness(&self, panes: &[PaneRef], deadline: Duration) -> Vec<PaneStatus>;

    /// The command a person runs to attach to the pane, if there is one.
    fn attach_command(&self, pane: &PaneRef) -> Option<Vec<String>>;

    /// The steps the adapter would take for `op`, without taking them.
    fn plan(&self, op: &Operation<'_>) -> Result<Vec<PlanStep>, AdapterError>;
}

/// Compile-time proof that the trait is usable as `dyn TerminalAdapter`.
fn _assert(_: &dyn TerminalAdapter) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::RecordingAdapter;

    fn pane() -> PaneRef {
        PaneRef {
            adapter: AdapterKind::from("tmux"),
            target: "rally:0.1".to_string(),
            binding: BTreeMap::from([("session_id".to_string(), "$3".to_string())]),
        }
    }

    #[test]
    fn adapter_is_object_safe_and_shareable() {
        fn assert_send_sync<T: Send + Sync + ?Sized>() {}
        assert_send_sync::<dyn TerminalAdapter>();
        let boxed: Box<dyn TerminalAdapter> = Box::new(RecordingAdapter::new("tmux"));
        _assert(boxed.as_ref());
        assert_eq!(boxed.descriptor().adapter_id.as_str(), "tmux");
    }

    #[test]
    fn pane_ref_round_trips_through_serde() {
        let pane = pane();
        let json = serde_json::to_value(&pane).unwrap();
        assert_eq!(json["adapter"], "tmux");
        assert_eq!(serde_json::from_value::<PaneRef>(json).unwrap(), pane);
        let bare: PaneRef = serde_json::from_str(r#"{"adapter":"ptyd","target":"p1"}"#).unwrap();
        assert!(bare.binding.is_empty());
    }

    #[test]
    fn plan_step_round_trips_through_serde() {
        let steps = vec![
            PlanStep::Argv {
                argv: vec!["tmux".to_string(), "send-keys".to_string()],
            },
            PlanStep::Rpc {
                method: "pane.write".to_string(),
                params: serde_json::json!({"pane": "p1", "seq": 7}),
            },
        ];
        let json = serde_json::to_string(&steps).unwrap();
        assert_eq!(serde_json::from_str::<Vec<PlanStep>>(&json).unwrap(), steps);
    }

    #[test]
    fn pane_status_round_trips_through_serde() {
        for liveness in [
            PaneLiveness::Alive,
            PaneLiveness::Dead,
            PaneLiveness::Unknown("socket closed".to_string()),
        ] {
            let status = PaneStatus {
                pane: pane(),
                liveness,
            };
            let json = serde_json::to_string(&status).unwrap();
            assert_eq!(serde_json::from_str::<PaneStatus>(&json).unwrap(), status);
        }
    }

    #[test]
    fn errors_display_and_chain() {
        let error = WriteError::OutcomeUnknown(AdapterError::Timeout);
        assert_eq!(error.to_string(), "write outcome unknown: deadline passed");
        let source = std::error::Error::source(&error).unwrap();
        assert_eq!(source.to_string(), "deadline passed");
        assert_eq!(
            AdapterError::IdentityMismatch("pid changed".to_string()).to_string(),
            "pane identity mismatch: pid changed"
        );
    }

    #[test]
    fn condition_refusals_say_nothing_was_written() {
        assert_eq!(
            AdapterError::OwnerActive.to_string(),
            "the person at the pane is typing, so nothing was written"
        );
        assert_eq!(
            AdapterError::OutputMoved { current: 42 }.to_string(),
            "the pane's output moved to position 42 since the sender looked, so nothing was written"
        );
    }

    #[test]
    fn default_conditions_ask_for_nothing() {
        let none = WriteConditions::default();
        assert!(none.is_unconditional());
        assert_eq!(none.owner_idle, None);
        assert_eq!(none.if_output_offset, None);
        for set in [
            WriteConditions {
                owner_idle: Some(Duration::from_millis(1500)),
                ..Default::default()
            },
            WriteConditions {
                if_output_offset: Some(0),
                ..Default::default()
            },
        ] {
            assert!(!set.is_unconditional());
        }
    }

    #[test]
    fn adapters_do_not_claim_write_conditions_by_default() {
        let boxed: Box<dyn TerminalAdapter> = Box::new(RecordingAdapter::new("tmux"));
        assert!(!boxed.supports_write_conditions());
        let able: Box<dyn TerminalAdapter> =
            Box::new(RecordingAdapter::new("ptyd").support_write_conditions());
        assert!(able.supports_write_conditions());
    }
}
