// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
// SPDX-License-Identifier: Apache-2.0

//! Read-only lifecycle derived from the original handoff and counted responses.
//! A missing response is never permission to perform the effect a second time.
use crate::store::{Fact, ReplyState};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct Assignment {
    pub(crate) diagnosis: &'static str,
    pub(crate) next_action: &'static str,
    ack_by: Option<String>,
    first_response_at: Option<String>,
    accepted_at: Option<String>,
    result_at: Option<String>,
    clock_valid: bool,
    retry_allowed: bool,
    last_progress_at: Option<String>,
    progress_window_secs: Option<i64>,
    silence_secs: Option<i64>,
    ack_late: Option<bool>,
    progress_late: Option<bool>,
}

fn timestamp(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.to_utc())
}

pub(crate) fn project(
    item: &Fact,
    reply: &ReplyState,
    by_id: &std::collections::BTreeMap<&str, &Fact>,
    result: Option<&Fact>,
    progress_secs: Option<i64>,
    now: DateTime<Utc>,
) -> Option<Assignment> {
    if reply.kind != "handoff" || reply.receiver_answered.is_none() {
        return None;
    }
    let deadline = crate::ack_by_from_evidence(&item.evidence);
    let mut out = Assignment {
        diagnosis: "withdrawn",
        next_action: "stop",
        ack_by: deadline.as_ref().map(|(s, _)| s.clone()),
        first_response_at: None,
        accepted_at: None,
        result_at: result.map(|r| r.created_at.clone()),
        clock_valid: true,
        retry_allowed: false,
        last_progress_at: None,
        progress_window_secs: progress_secs,
        silence_secs: None,
        ack_late: None,
        progress_late: None,
    };
    if reply.state == "retracted" {
        return Some(out);
    }
    // Use the same receiver and session rules as inbox. A receipt can
    // close the ledger before an artifact arrives. Measure the first actual
    // evidence, ignoring subsequent replays and post-closure heartbeats.
    let mut previous = timestamp(&item.created_at);
    let mut skew = previous.is_none_or(|t| t > now)
        || deadline
            .as_ref()
            .is_some_and(|(_, d)| previous.is_some_and(|t| *d < t))
        || (deadline.is_none()
            && item
                .evidence
                .iter()
                .any(|s| s.starts_with(crate::ACK_BY_MARKER)));
    let mut last = None;
    let mut first = None;
    let mut terminal = None;
    let mut closed = false;
    for event in &reply.history {
        let time = timestamp(&event.at);
        skew |= time.is_none_or(|t| t > now || previous.is_some_and(|p| t < p));
        previous = time;
        if event.state == "expired" {
            terminal = time;
            break;
        }
        let receiver = by_id
            .get(event.event_id.as_str())
            .is_some_and(|f| crate::store::receiver_ack_closes_obligation(item, f));
        if receiver && out.first_response_at.is_none() {
            first = time;
            out.first_response_at = Some(event.at.clone());
        }
        if event.state == "done" {
            if result.is_none_or(|r| r.event_id == event.event_id) {
                terminal = time;
                break;
            }
            // An earlier receiver receipt starts the wait for evidence.
            if receiver && !closed {
                last = time;
                out.last_progress_at = Some(event.at.clone());
            }
            closed = true;
            continue;
        }
        if !closed && receiver && matches!(event.state.as_str(), "acked" | "accepted") {
            if event.state == "accepted" && out.accepted_at.is_none() {
                out.accepted_at = Some(event.at.clone());
            }
            last = time;
            out.last_progress_at = Some(event.at.clone());
        }
    }
    out.clock_valid = !skew;
    let end = terminal.unwrap_or(now);
    if !skew {
        out.ack_late = deadline.map(|(_, due)| first.map_or(end >= due, |at| at > due));
        if matches!(reply.state.as_str(), "pending" | "acked" | "accepted") {
            out.silence_secs = last.or(previous).map(|t| (now - t).num_seconds());
        }
        out.progress_late = last.zip(progress_secs).map(|(at, limit)| {
            let wait = end - at;
            let bound = chrono::Duration::seconds(limit);
            if terminal.is_some() {
                wait > bound
            } else {
                wait >= bound
            }
        });
    }
    let stale = out.progress_late == Some(true);
    (out.diagnosis, out.next_action) = match reply.state.as_str() {
        "expired" => ("expired", "reconcile_before_reassigning"),
        "rejected" => ("rejected", "review_assignment"),
        "done" if reply.receiver_answered != Some(true) => {
            ("receiver_unconfirmed", "check_owner_and_inbox")
        }
        "done" if result.is_none() => ("closed_without_evidence", "request_evidence"),
        "done" if stale || out.ack_late == Some(true) => ("late_result", "verify_evidence"),
        "done" => ("result_reported", "verify_evidence"),
        _ if skew => ("clock_invalid", "check_timestamps"),
        "pending" if out.ack_late == Some(true) => ("ack_overdue", "check_owner_and_inbox"),
        "pending" => ("awaiting_ack", "wait"),
        _ if stale => ("progress_overdue", "request_checkpoint"),
        "acked" => ("acknowledged", "confirm_acceptance"),
        "accepted" => ("accepted", "monitor_progress"),
        _ => ("unknown", "inspect_history"),
    };
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{FactKind, project_reply_state};
    const BASE: &str = "2026-12-12T12:00:00Z";

    fn request() -> Fact {
        Fact {
            kind: FactKind::Handoff,
            event_id: "task".into(),
            target: Some("reader".into()),
            tool: Some("sender".into()),
            seq: 1,
            created_at: BASE.into(),
            evidence: vec!["ack-by:2026-12-12T12:00:10Z".into()],
            ..Default::default()
        }
    }

    fn assess(item: &Fact, replies: &[Fact], now: &str) -> Assignment {
        let facts = replies.iter().map(|r| (r.event_id.as_str(), r)).collect();
        let state = project_reply_state(item, replies, &Default::default()).unwrap();
        let result = replies
            .iter()
            .find(|r| crate::store::artifact_is_completion_evidence(item, r));
        project(
            item,
            &state,
            &facts,
            result,
            Some(10),
            timestamp(now).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn missing_ack_and_bad_clock_never_authorize_reassignment() {
        let item = request();
        assert_eq!(assess(&item, &[], BASE).diagnosis, "awaiting_ack");
        let overdue = assess(&item, &[], "2026-12-12T12:00:10Z");
        assert_eq!(overdue.diagnosis, "ack_overdue");
        assert!(!overdue.retry_allowed);
        let skew = assess(&item, &[], "2026-12-12T11:59:59Z");
        assert_eq!(skew.diagnosis, "clock_invalid");
        assert!(skew.ack_late.is_none());
        assert!(!skew.clock_valid);
    }

    #[test]
    fn receipt_does_not_hide_late_evidence() {
        let item = request();
        let receipt = Fact {
            kind: FactKind::Receipt,
            tool: Some("reader".into()),
            event_id: "ack".into(),
            seq: 2,
            ref_id: Some(item.event_id.clone()),
            created_at: "2026-12-12T12:00:05Z".into(),
            ..Default::default()
        };
        let now = "2026-12-12T12:00:50Z";
        let closed = assess(&item, std::slice::from_ref(&receipt), now);
        assert_eq!(closed.diagnosis, "closed_without_evidence");
        let artifact = Fact {
            kind: FactKind::Artifact,
            seq: 3,
            event_id: "report".into(),
            evidence: vec!["run-log".into()],
            created_at: "2026-12-12T12:00:40Z".into(),
            ..receipt.clone()
        };
        let row = assess(&item, &[receipt, artifact], now);
        assert_eq!(row.diagnosis, "late_result");
        assert_eq!(row.ack_late, Some(false));
        assert_eq!(row.progress_late, Some(true));
        assert_eq!(row.result_at.as_deref(), Some("2026-12-12T12:00:40Z"));
        assert_eq!(row.next_action, "verify_evidence");
        assert!(!row.retry_allowed);
    }
}
