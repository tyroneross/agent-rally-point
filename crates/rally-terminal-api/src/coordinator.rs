// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Ledger-first delivery: commit, write once, record.

use std::fmt;
use std::time::Duration;

use rally_protocol::delivery::DeliveryAttemptOutcome;

use crate::{AdapterError, FramedInput, PaneRef, TerminalAdapter, WriteError};

/// One instruction bound for a pane. It holds sealed input, so a directive
/// cannot carry unframed text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Directive {
    /// Caller-chosen stable identifier, used by the ledger to deduplicate.
    pub id: String,
    /// The sealed text to write.
    pub input: FramedInput,
}

impl Directive {
    /// Pair an identifier with sealed input.
    pub fn new(id: impl Into<String>, input: FramedInput) -> Self {
        Self {
            id: id.into(),
            input,
        }
    }
}

/// Why a ledger call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LedgerError(pub String);

impl fmt::Display for LedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ledger error: {}", self.0)
    }
}

impl std::error::Error for LedgerError {}

/// The room ledger, as far as delivery needs it.
pub trait DirectiveLedger {
    /// Durably append the directive and return its sequence.
    fn commit(&mut self, directive: &Directive) -> Result<u64, LedgerError>;

    /// Append what happened to the delivery attempt for `seq`.
    fn record(
        &mut self,
        seq: u64,
        outcome: &DeliveryAttemptOutcome,
        detail: &str,
    ) -> Result<(), LedgerError>;
}

/// What [`deliver_committed`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryReport {
    /// Ledger sequence of the committed directive. `None` only when the commit
    /// failed, in which case no adapter was called.
    pub sequence: Option<u64>,
    /// What happened to the write.
    pub outcome: DeliveryAttemptOutcome,
    /// The adapter's or ledger's own account of the outcome.
    pub detail: String,
    /// Whether the caller may send again without risk of typing the text
    /// twice. True only when nothing reached the pane.
    pub retry_safe: bool,
    /// Whether `outcome` was appended to the ledger.
    pub outcome_recorded: bool,
    /// The commit failure, when the commit failed.
    pub commit_error: Option<LedgerError>,
    /// The adapter failure, when the write failed.
    pub adapter_error: Option<AdapterError>,
    /// The record failure, when the outcome could not be appended.
    pub record_error: Option<LedgerError>,
}

impl DeliveryReport {
    /// Whether the directive is in the ledger without its outcome. The caller
    /// holds the only copy of the outcome and must persist it another way.
    pub fn evidence_gap(&self) -> bool {
        self.sequence.is_some() && !self.outcome_recorded
    }
}

/// Commit `directive` to the ledger, write it to `pane` once, and record the
/// outcome.
///
/// Order is fixed: no adapter method runs before `commit` returns `Ok`, and
/// `deliver` is the only adapter method called. The function never retries.
/// The caller decides, using [`DeliveryReport::retry_safe`].
pub fn deliver_committed(
    ledger: &mut dyn DirectiveLedger,
    adapter: &dyn TerminalAdapter,
    pane: &PaneRef,
    directive: &Directive,
    deadline: Duration,
) -> DeliveryReport {
    let seq = match ledger.commit(directive) {
        Ok(seq) => seq,
        Err(error) => {
            return DeliveryReport {
                sequence: None,
                outcome: DeliveryAttemptOutcome::FailedBeforeSend,
                detail: format!("directive was not committed: {error}"),
                retry_safe: true,
                outcome_recorded: false,
                commit_error: Some(error),
                adapter_error: None,
                record_error: None,
            };
        }
    };

    let (outcome, detail, retry_safe, adapter_error) =
        match adapter.deliver(pane, seq, &directive.input, deadline) {
            Ok(evidence) => match evidence.outcome {
                DeliveryAttemptOutcome::TransportSent
                | DeliveryAttemptOutcome::TargetAcknowledged
                | DeliveryAttemptOutcome::Completed => {
                    (evidence.outcome, evidence.detail, false, None)
                }
                // A successful write cannot report a pre-send or failed state.
                // Treat the contradiction as unknown so nobody retries on it.
                other => (
                    DeliveryAttemptOutcome::OutcomeUnknown,
                    format!(
                        "adapter returned {other:?} from a successful write: {}",
                        evidence.detail
                    ),
                    false,
                    None,
                ),
            },
            Err(WriteError::NotWritten(cause)) => (
                DeliveryAttemptOutcome::FailedBeforeSend,
                cause.to_string(),
                true,
                Some(cause),
            ),
            Err(WriteError::OutcomeUnknown(cause)) => (
                DeliveryAttemptOutcome::OutcomeUnknown,
                cause.to_string(),
                false,
                Some(cause),
            ),
        };

    let record_error = ledger.record(seq, &outcome, &detail).err();
    DeliveryReport {
        sequence: Some(seq),
        outcome,
        detail,
        retry_safe,
        outcome_recorded: record_error.is_none(),
        commit_error: None,
        adapter_error,
        record_error,
    }
}
