// SPDX-License-Identifier: Apache-2.0
//! A missing terminal is a reason to check ownership, never permission to replay.
use super::*;

#[derive(JsonSchema, Serialize)]
pub(super) struct Alert {
    pub event_id: String,
    pub target: String,
    pub reason: &'static str,
    pub retry_allowed: bool,
}

pub(super) fn collect(room: &RoomStore, snapshot: &RoomSnapshot, tool: &str) -> Result<Vec<Alert>> {
    Ok(collect_for(room, snapshot, |sender| sender == tool)?
        .remove(tool)
        .unwrap_or_default())
}

/// Batch the reply and session checks once when a direct reader already has
/// the complete snapshot. Routed readers operate on each bounded snapshot.
pub(super) fn collect_for(
    room: &RoomStore,
    snapshot: &RoomSnapshot,
    include: impl Fn(&str) -> bool,
) -> Result<BTreeMap<String, Vec<Alert>>> {
    let sent: Vec<_> = snapshot
        .open_handoffs
        .iter()
        .filter(|f| {
            f.tool.as_deref().is_some_and(&include)
                && f.ref_id.is_none()
                && store::fact_is_addressed_obligation(f)
        })
        .collect();
    if sent.is_empty() {
        return Ok(BTreeMap::new());
    }
    let ids: Vec<_> = sent.iter().map(|f| f.event_id.clone()).collect();
    let replies = room.batch_reply_facts(&ids)?;
    let open: BTreeMap<_, _> = discovery::project_batch_replies(&ids, &replies, Some(600))
        .into_iter()
        .filter_map(|row| {
            let reply = row.reply?;
            matches!(reply.state.as_str(), "pending" | "acked" | "accepted").then_some((
                row.event_id,
                (
                    reply.state == "pending",
                    row.assignment
                        .is_some_and(|a| a.diagnosis == "progress_overdue"),
                ),
            ))
        })
        .collect();
    if open.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut sessions = room.facts_of_kinds(&["session".into()])?;
    sessions.sort_by_key(|f| f.seq);
    let targets: BTreeSet<_> = sent.iter().filter_map(|f| f.target.as_deref()).collect();
    let active = active_session_facts_from_facts(sessions.clone())
        .into_iter()
        .filter(|(_, s)| targets.contains(s.tool.as_str()))
        .collect::<Vec<_>>();
    let live = probe_session_liveness(&active, BackendBins::default());
    let now = rally_time::Timestamp::now_utc();
    let mut alerts = BTreeMap::<String, Vec<Alert>>::new();
    let runner = BackendRunner::new(Backend::Tmux, BackendBins::default());
    let mut bindings = BTreeMap::new();
    for f in sent {
        let Some(&(pending, overdue)) = open.get(&f.event_id) else {
            continue;
        };
        let (Some(target), Some(sender)) = (f.target.as_deref(), f.tool.as_ref()) else {
            continue;
        };
        // Look up the managed generation that existed at send time. A new
        // terminal with the same name must not hide a stopped predecessor.
        let at_send = sessions
            .iter()
            .rev()
            .find(|s| s.seq <= f.seq && s.session.as_ref().is_some_and(|v| v.tool == target));
        let reason = at_send
            .and_then(|record| {
                let session = record.session.as_ref()?;
                let id = &session.session_id;
                if record.status.as_deref() == Some("stopped")
                    || sessions.iter().any(|s| {
                        s.seq > f.seq
                            && s.status.as_deref() == Some("stopped")
                            && s.session.as_ref().is_some_and(|v| &v.session_id == id)
                    })
                {
                    Some("recipient_stopped")
                } else if live.get(id) == Some(&SessionLiveness::Stale)
                    || (session.tmux_binding.is_some()
                        && !*bindings
                            .entry(record.seq)
                            .or_insert_with(|| runner.live_target(session).is_ok()))
                {
                    Some("recipient_unreachable")
                } else {
                    None
                }
            })
            .or_else(|| overdue.then_some("progress_overdue"))
            .or_else(|| {
                ack_by_from_evidence(&f.evidence)
                    .filter(|(_, deadline)| pending && now >= *deadline)
                    .map(|_| "ack_overdue")
            });
        if let Some(reason) = reason {
            alerts.entry(sender.clone()).or_default().push(Alert {
                event_id: f.event_id.clone(),
                target: target.to_owned(),
                reason,
                retry_allowed: false,
            });
        }
    }
    Ok(alerts)
}
