// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! In-memory adapter and ledger that append every call to one shared log.
//!
//! Give both the same [`EventLog`] and a test can assert the order of ledger
//! and adapter calls across the two.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rally_protocol::adapter::{AdapterDeliveryGrade, AdapterOperation, AgentAdapterDescriptorV1};
use rally_protocol::delivery::{AdapterKind, DeliveryAttemptOutcome};

use crate::{
    AdapterError, Availability, Directive, DirectiveLedger, FramedInput, LedgerError, Operation,
    PaneLiveness, PaneRef, PaneStatus, PlanStep, StartSpec, TerminalAdapter, WriteConditions,
    WriteError, WriteEvidence,
};

/// Call log shared by a [`RecordingAdapter`] and a [`RecordingLedger`].
pub type EventLog = Arc<Mutex<Vec<String>>>;

/// A new, empty [`EventLog`].
pub fn event_log() -> EventLog {
    Arc::new(Mutex::new(Vec::new()))
}

fn push(log: &EventLog, event: String) {
    log.lock().expect("event log lock").push(event);
}

/// Adapter that logs each call as `adapter.<method>` and returns scripted
/// results.
pub struct RecordingAdapter {
    descriptor: AgentAdapterDescriptorV1,
    log: EventLog,
    deliveries: Mutex<VecDeque<Result<WriteEvidence, WriteError>>>,
    written: Mutex<Vec<(u64, String)>>,
    conditions: Mutex<Vec<WriteConditions>>,
    supports_write_conditions: bool,
}

impl RecordingAdapter {
    /// An adapter with its own log.
    pub fn new(kind: &str) -> Self {
        Self::with_log(kind, event_log())
    }

    /// An adapter that appends to `log`.
    pub fn with_log(kind: &str, log: EventLog) -> Self {
        Self {
            descriptor: AgentAdapterDescriptorV1::new(
                AdapterKind::from(kind),
                AdapterDeliveryGrade::UnverifiedTransport,
                [
                    AdapterOperation::Start,
                    AdapterOperation::Deliver,
                    AdapterOperation::Capture,
                    AdapterOperation::Stop,
                    AdapterOperation::Probe,
                ],
            ),
            log,
            deliveries: Mutex::new(VecDeque::new()),
            written: Mutex::new(Vec::new()),
            conditions: Mutex::new(Vec::new()),
            supports_write_conditions: false,
        }
    }

    /// Make `supports_write_conditions` return true. It returns false until
    /// this is called.
    pub fn support_write_conditions(mut self) -> Self {
        self.supports_write_conditions = true;
        self
    }

    /// Queue the result of the next unscripted `deliver` call. With nothing
    /// queued, `deliver` returns `TransportSent`.
    pub fn script_deliver(self, result: Result<WriteEvidence, WriteError>) -> Self {
        self.deliveries
            .lock()
            .expect("script lock")
            .push_back(result);
        self
    }

    /// The log this adapter appends to.
    pub fn log(&self) -> EventLog {
        Arc::clone(&self.log)
    }

    /// Every `(seq, framed text)` passed to `deliver`, in call order.
    pub fn written(&self) -> Vec<(u64, String)> {
        self.written.lock().expect("written lock").clone()
    }

    /// The conditions passed to each `deliver` call, in call order.
    pub fn conditions_seen(&self) -> Vec<WriteConditions> {
        self.conditions.lock().expect("conditions lock").clone()
    }

    fn pane(&self, target: &str) -> PaneRef {
        PaneRef {
            adapter: self.descriptor.adapter_id.clone(),
            target: target.to_string(),
            binding: Default::default(),
        }
    }
}

impl TerminalAdapter for RecordingAdapter {
    fn descriptor(&self) -> &AgentAdapterDescriptorV1 {
        push(&self.log, "adapter.descriptor".to_string());
        &self.descriptor
    }

    fn probe(&self, _deadline: Duration) -> Result<Availability, AdapterError> {
        push(&self.log, "adapter.probe".to_string());
        Ok(Availability {
            ready: true,
            version: None,
            detail: "recording adapter".to_string(),
        })
    }

    fn start(&self, spec: &StartSpec, _deadline: Duration) -> Result<PaneRef, AdapterError> {
        push(&self.log, format!("adapter.start {}", spec.name));
        Ok(self.pane(&spec.name))
    }

    fn deliver(
        &self,
        pane: &PaneRef,
        seq: u64,
        input: &FramedInput,
        conditions: &WriteConditions,
        _deadline: Duration,
    ) -> Result<WriteEvidence, WriteError> {
        push(
            &self.log,
            format!("adapter.deliver {} seq={seq}", pane.target),
        );
        self.written
            .lock()
            .expect("written lock")
            .push((seq, input.as_str().to_string()));
        self.conditions
            .lock()
            .expect("conditions lock")
            .push(conditions.clone());
        self.deliveries
            .lock()
            .expect("script lock")
            .pop_front()
            .unwrap_or_else(|| {
                Ok(WriteEvidence {
                    outcome: DeliveryAttemptOutcome::TransportSent,
                    detail: "recorded".to_string(),
                })
            })
    }

    fn supports_write_conditions(&self) -> bool {
        push(&self.log, "adapter.supports_write_conditions".to_string());
        self.supports_write_conditions
    }

    fn capture(
        &self,
        pane: &PaneRef,
        _lines: usize,
        _deadline: Duration,
    ) -> Result<String, AdapterError> {
        push(&self.log, format!("adapter.capture {}", pane.target));
        Ok(String::new())
    }

    fn stop(&self, pane: &PaneRef, _deadline: Duration) -> Result<(), AdapterError> {
        push(&self.log, format!("adapter.stop {}", pane.target));
        Ok(())
    }

    fn liveness(&self, panes: &[PaneRef], _deadline: Duration) -> Vec<PaneStatus> {
        push(&self.log, "adapter.liveness".to_string());
        panes
            .iter()
            .map(|pane| PaneStatus {
                pane: pane.clone(),
                liveness: PaneLiveness::Alive,
            })
            .collect()
    }

    fn attach_command(&self, pane: &PaneRef) -> Option<Vec<String>> {
        push(&self.log, format!("adapter.attach_command {}", pane.target));
        None
    }

    fn plan(&self, _op: &Operation<'_>) -> Result<Vec<PlanStep>, AdapterError> {
        push(&self.log, "adapter.plan".to_string());
        Ok(Vec::new())
    }
}

/// Ledger that logs each call as `ledger.<method>` and returns scripted
/// results.
pub struct RecordingLedger {
    log: EventLog,
    next_seq: u64,
    commit_error: Option<LedgerError>,
    record_error: Option<LedgerError>,
    /// Every outcome passed to `record`, in call order.
    pub recorded: Vec<(u64, DeliveryAttemptOutcome, String)>,
}

impl RecordingLedger {
    /// A ledger that appends to `log` and hands out sequences from 1.
    pub fn with_log(log: EventLog) -> Self {
        Self {
            log,
            next_seq: 1,
            commit_error: None,
            record_error: None,
            recorded: Vec::new(),
        }
    }

    /// Set the sequence the next `commit` returns.
    pub fn next_seq(mut self, seq: u64) -> Self {
        self.next_seq = seq;
        self
    }

    /// Make every `commit` fail with `error`.
    pub fn fail_commit(mut self, error: &str) -> Self {
        self.commit_error = Some(LedgerError(error.to_string()));
        self
    }

    /// Make every `record` fail with `error`.
    pub fn fail_record(mut self, error: &str) -> Self {
        self.record_error = Some(LedgerError(error.to_string()));
        self
    }
}

impl DirectiveLedger for RecordingLedger {
    fn commit(&mut self, directive: &Directive) -> Result<u64, LedgerError> {
        push(&self.log, format!("ledger.commit {}", directive.id));
        if let Some(error) = &self.commit_error {
            return Err(error.clone());
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        Ok(seq)
    }

    fn record(
        &mut self,
        seq: u64,
        outcome: &DeliveryAttemptOutcome,
        detail: &str,
    ) -> Result<(), LedgerError> {
        push(&self.log, format!("ledger.record seq={seq} {outcome:?}"));
        if let Some(error) = &self.record_error {
            return Err(error.clone());
        }
        self.recorded.push((seq, *outcome, detail.to_string()));
        Ok(())
    }
}
