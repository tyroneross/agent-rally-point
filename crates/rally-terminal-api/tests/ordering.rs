// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! `deliver_committed` writes the ledger before any terminal call.

use std::time::Duration;

use rally_protocol::delivery::{AdapterKind, DeliveryAttemptOutcome};
use rally_terminal_api::testing::{EventLog, RecordingAdapter, RecordingLedger, event_log};
use rally_terminal_api::{
    AdapterError, Directive, FramedInput, InputOrigin, LedgerError, PaneRef, WriteError,
    WriteEvidence, deliver_committed,
};

const DEADLINE: Duration = Duration::from_secs(2);

fn pane() -> PaneRef {
    PaneRef {
        adapter: AdapterKind::from("tmux"),
        target: "pane-1".to_string(),
        binding: Default::default(),
    }
}

fn directive() -> Directive {
    let origin = InputOrigin::Agent {
        signal: "CLAUDECODE".to_string(),
    };
    Directive::new(
        "d-1",
        FramedInput::seal("run the tests", "lead", &origin).unwrap(),
    )
}

fn events(log: &EventLog) -> Vec<String> {
    log.lock().unwrap().clone()
}

fn adapter_calls(log: &EventLog) -> Vec<String> {
    events(log)
        .into_iter()
        .filter(|event| event.starts_with("adapter."))
        .collect()
}

#[test]
fn rule_1_commit_precedes_every_adapter_call() {
    let log = event_log();
    let adapter = RecordingAdapter::with_log("tmux", log.clone());
    let mut ledger = RecordingLedger::with_log(log.clone()).next_seq(41);

    let report = deliver_committed(&mut ledger, &adapter, &pane(), &directive(), DEADLINE);

    assert_eq!(
        events(&log),
        [
            "ledger.commit d-1",
            "adapter.deliver pane-1 seq=41",
            "ledger.record seq=41 TransportSent",
        ]
    );
    assert_eq!(report.sequence, Some(41));
    assert_eq!(report.outcome, DeliveryAttemptOutcome::TransportSent);
    assert!(report.outcome_recorded && !report.evidence_gap() && !report.retry_safe);
    assert_eq!(
        adapter.written(),
        [(41, directive().input.as_str().to_string())]
    );
}

#[test]
fn rule_2_failed_commit_calls_no_adapter_method() {
    let log = event_log();
    let adapter = RecordingAdapter::with_log("tmux", log.clone());
    let mut ledger = RecordingLedger::with_log(log.clone()).fail_commit("disk full");

    let report = deliver_committed(&mut ledger, &adapter, &pane(), &directive(), DEADLINE);

    assert_eq!(events(&log), ["ledger.commit d-1"]);
    assert!(adapter.written().is_empty());
    assert_eq!(report.sequence, None);
    assert_eq!(report.outcome, DeliveryAttemptOutcome::FailedBeforeSend);
    assert_eq!(
        report.commit_error,
        Some(LedgerError("disk full".to_string()))
    );
    assert!(report.retry_safe && !report.evidence_gap());
}

#[test]
fn rule_3_unknown_outcome_is_recorded_and_never_retried() {
    let log = event_log();
    let adapter = RecordingAdapter::with_log("tmux", log.clone())
        .script_deliver(Err(WriteError::OutcomeUnknown(AdapterError::Timeout)));
    let mut ledger = RecordingLedger::with_log(log.clone());

    let report = deliver_committed(&mut ledger, &adapter, &pane(), &directive(), DEADLINE);

    assert_eq!(adapter_calls(&log), ["adapter.deliver pane-1 seq=1"]);
    assert_eq!(
        ledger.recorded,
        [(
            1,
            DeliveryAttemptOutcome::OutcomeUnknown,
            "deadline passed".to_string()
        )]
    );
    assert_eq!(report.outcome, DeliveryAttemptOutcome::OutcomeUnknown);
    assert_eq!(report.adapter_error, Some(AdapterError::Timeout));
    assert!(!report.retry_safe);
}

#[test]
fn rule_4_not_written_is_recorded_and_reported_retry_safe() {
    let log = event_log();
    let cause = AdapterError::IdentityMismatch("pid changed".to_string());
    let adapter = RecordingAdapter::with_log("tmux", log.clone())
        .script_deliver(Err(WriteError::NotWritten(cause.clone())));
    let mut ledger = RecordingLedger::with_log(log.clone());

    let report = deliver_committed(&mut ledger, &adapter, &pane(), &directive(), DEADLINE);

    assert_eq!(adapter_calls(&log), ["adapter.deliver pane-1 seq=1"]);
    assert_eq!(ledger.recorded.len(), 1);
    assert_eq!(
        ledger.recorded[0].1,
        DeliveryAttemptOutcome::FailedBeforeSend
    );
    assert_eq!(report.outcome, DeliveryAttemptOutcome::FailedBeforeSend);
    assert_eq!(report.adapter_error, Some(cause));
    assert!(report.retry_safe);
}

#[test]
fn rule_5_adapter_failure_keeps_the_committed_sequence() {
    for failure in [
        WriteError::NotWritten(AdapterError::Unavailable("no server".to_string())),
        WriteError::OutcomeUnknown(AdapterError::TransportFailed("EPIPE".to_string())),
    ] {
        let log = event_log();
        let adapter = RecordingAdapter::with_log("tmux", log.clone()).script_deliver(Err(failure));
        let mut ledger = RecordingLedger::with_log(log.clone()).next_seq(9);

        let report = deliver_committed(&mut ledger, &adapter, &pane(), &directive(), DEADLINE);

        assert_eq!(report.sequence, Some(9));
        assert_eq!(events(&log)[0], "ledger.commit d-1");
        assert!(report.outcome_recorded);
    }
}

#[test]
fn rule_6_record_failure_keeps_write_evidence_and_flags_the_gap() {
    let log = event_log();
    let adapter =
        RecordingAdapter::with_log("tmux", log.clone()).script_deliver(Ok(WriteEvidence {
            outcome: DeliveryAttemptOutcome::TargetAcknowledged,
            detail: "ack 7f".to_string(),
        }));
    let mut ledger = RecordingLedger::with_log(log.clone()).fail_record("lock timeout");

    let report = deliver_committed(&mut ledger, &adapter, &pane(), &directive(), DEADLINE);

    assert_eq!(report.sequence, Some(1));
    assert_eq!(report.outcome, DeliveryAttemptOutcome::TargetAcknowledged);
    assert_eq!(report.detail, "ack 7f");
    assert_eq!(
        report.record_error,
        Some(LedgerError("lock timeout".to_string()))
    );
    assert!(report.evidence_gap() && !report.outcome_recorded && !report.retry_safe);
    assert_eq!(adapter_calls(&log), ["adapter.deliver pane-1 seq=1"]);
}

#[test]
fn contradictory_success_evidence_is_recorded_as_unknown() {
    for claimed in [
        DeliveryAttemptOutcome::Planned,
        DeliveryAttemptOutcome::FailedBeforeSend,
        DeliveryAttemptOutcome::FailedAfterSend,
    ] {
        let log = event_log();
        let adapter =
            RecordingAdapter::with_log("tmux", log.clone()).script_deliver(Ok(WriteEvidence {
                outcome: claimed,
                detail: "odd".to_string(),
            }));
        let mut ledger = RecordingLedger::with_log(log.clone());

        let report = deliver_committed(&mut ledger, &adapter, &pane(), &directive(), DEADLINE);

        assert_eq!(report.outcome, DeliveryAttemptOutcome::OutcomeUnknown);
        assert!(!report.retry_safe);
    }
}
