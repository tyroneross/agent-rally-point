// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Local half of delivery in an explicitly enrolled room. Only the existing
//! framed handoff is sent. A peer cannot supply terminal text or pane names.
use super::*;
use delivery::valid_id;

pub(super) fn eligible(s: &ManagedSession) -> bool {
    !s.task_scoped
        && !s.daemon_registered
        && s.backend == "tmux"
        && s.tmux_binding.is_some()
        && s.tmux_binding_error.is_none()
        && matches!(
            s.agent.as_str(),
            "codex" | "cursor" | "claude" | "claude_code"
        )
}

pub(super) fn idle(runner: &BackendRunner, session: &ManagedSession, target: &str) -> bool {
    runner
        .capture(target, 0)
        .is_ok_and(|screen| retry_input_idle(&session.agent, &screen))
}

pub(super) fn lease(session: &ManagedSession) -> String {
    managed_protocol_session_id(&session.session_id, &session.tool)
}

// A persistent service cannot retain the direct writer lock across sleep,
// child CLI invocations, network calls, or a failed operation.
pub(super) fn with_room<T>(op: impl FnOnce(&RoomStore) -> Result<T>) -> Result<T> {
    let room = RoomStore::open()?;
    let result = op(&room);
    room.release_direct_ownership_for_daemon_handover()?;
    result
}

fn unique(sessions: Vec<(i64, ManagedSession)>) -> Vec<(i64, ManagedSession)> {
    let mut tools = BTreeMap::new();
    for (seq, s) in sessions {
        tools
            .entry(s.tool.clone())
            .and_modify(|slot| *slot = None)
            .or_insert(Some((seq, s)));
    }
    tools.into_values().flatten().collect()
}

pub(super) fn registered() -> Result<Vec<ManagedSession>> {
    Ok(registrations()?
        .into_iter()
        .map(|(_, session)| session)
        .collect())
}

// The raw session name can be reused after a stop. Never let a new sender
// inherit a pending outbound handoff from a previous use of its name.
pub(super) fn registrations() -> Result<Vec<(i64, ManagedSession)>> {
    let sessions = with_room(|room| {
        Ok(active_session_facts_from_facts(room.session_view_facts()?)
            .into_iter()
            .map(|(fact, s)| (fact.seq, s))
            .collect())
    })?;
    let runner = BackendRunner::new(Backend::Tmux, BackendBins::default());
    Ok(unique(sessions)
        .into_iter()
        .filter(|(_, s)| {
            eligible(s)
                && !s.session_id.is_empty()
                && !matches!(s.tool.as_str(), SYSTEM_TOOL | INJECT_SENDER_UNIDENTIFIED)
                && rally_protocol::ledger::validate_agent_id(&s.tool).is_ok()
                && runner.live_target(s).is_ok()
        })
        .collect())
}

pub(super) fn retryable(wake: &Fact, session: &ManagedSession) -> bool {
    wake.status.as_deref() == Some("failed")
        && wake.evidence.iter().any(|e| {
            matches!(
                e.as_str(),
                "transport_error:tmux_socket_denied" | "transport_error:tmux_input_busy"
            )
        })
        && retry_binding(session).is_some_and(|b| wake.evidence.contains(&b))
        && rally_time::parse(&wake.created_at).is_ok_and(|t| {
            (0..120)
                .contains(&(rally_time::Timestamp::now_utc().unix_timestamp() - t.unix_timestamp()))
        })
}

pub(super) fn tick(floor: i64, sessions: &[(i64, ManagedSession)]) -> Result<()> {
    if sessions.len() < 2 {
        return Ok(());
    }
    let sessions: BTreeMap<_, _> = sessions
        .iter()
        .map(|(seq, s)| (s.tool.as_str(), (*seq, s)))
        .collect();
    let work = with_room(|room| {
        let mut open = room.snapshot()?.open_handoffs;
        open.sort_by_key(|f| f.seq);
        let mut occupied = BTreeSet::new();
        let mut work = vec![];
        for f in open {
            let (Some(sender), Some(target)) = (f.tool.as_deref(), f.target.as_deref()) else {
                continue;
            };
            let Some(&(receiver_seq, receiver)) = sessions.get(target) else {
                continue;
            };
            if f.seq <= floor.max(receiver_seq)
                || sender == target
                || occupied.contains(target)
                || store::handoff_is_protocol_response(&f)
            {
                continue;
            }
            let facts = room.reply_facts(&f.event_id)?;
            if prior_receiver_ack(&facts, &f.event_id, target).is_some() {
                continue;
            }
            let wakes: Vec<_> = facts
                .iter()
                .filter(|w| w.kind == FactKind::Wake && w.ref_id.as_deref() == Some(&f.event_id))
                .collect();
            if wakes
                .iter()
                .any(|w| matches!(w.status.as_deref(), Some("sent_unverified" | "delivered")))
            {
                occupied.insert(target.to_owned());
                continue;
            }
            let (Some(&(sender_seq, owner)), [wake]) = (sessions.get(sender), wakes.as_slice())
            else {
                continue;
            };
            if f.seq <= sender_seq
                || f.from_session_id.as_deref() != Some(lease(owner).as_str())
                || !retryable(wake, receiver)
            {
                continue;
            }
            occupied.insert(target.to_owned());
            work.push((owner, receiver, f.event_id, wake.event_id.clone()));
        }
        Ok(work)
    })?;
    let runner = BackendRunner::new(Backend::Tmux, BackendBins::default());
    for (owner, receiver, id, wake) in work {
        let Ok(target) = runner.live_target(receiver) else {
            continue;
        };
        if runner.live_target(owner).is_err() || !idle(&runner, receiver, &target) {
            continue;
        }
        // Use a child so session identity is never changed globally in the
        // service. The CLI rechecks both facts, authority, the pane binding,
        // prior ACK and the durable exclusive retry reservation.
        let status = Command::new(
            env::current_exe().map_err(RallyError::io("resolve Rally for local retry"))?,
        )
        .args([
            "inject",
            &receiver.tool,
            "--handoff",
            &id,
            "--tool",
            &owner.tool,
            "--retry-wake",
            &wake,
            "--json",
        ])
        .env("RALLY_SESSION_ID", &owner.session_id)
        .env("RALLY_AGENT_ID", &owner.session_id)
        .env("RALLY_TOOL_ID", &owner.tool)
        .env("RALLY_MANAGED_SESSION_MODE", "persistent")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .map_err(RallyError::io("start local handoff retry"))?;
        if !status.success() {
            eprintln!("Local retry withheld for {id}");
        }
    }
    Ok(())
}

/// The authenticated importer must have already recorded a handoff in this
/// room under the same stable sender lease and pinned the receiver binding.
pub(super) fn deliver(sender: &str, target: &str, id: &str, binding: &str) -> Result<&'static str> {
    if sender == target
        || matches!(sender, SYSTEM_TOOL | INJECT_SENDER_UNIDENTIFIED)
        || !valid_id(id)
        || rally_protocol::ledger::validate_agent_id(sender).is_err()
        || et_router_health::et_router_owns_delivery(target, et_router_health::now_ms())
    {
        return Ok("withheld");
    }
    let Some(session) = registered()?.into_iter().find(|s| s.tool == target) else {
        return Ok("pending");
    };
    if retry_binding(&session).as_deref() != Some(binding) {
        return Ok("withheld");
    }
    let runner = BackendRunner::new(Backend::Tmux, BackendBins::default());
    let Ok(pane) = runner.live_target(&session) else {
        return Ok("pending");
    };
    if !idle(&runner, &session, &pane) {
        return Ok("pending");
    }
    with_room(|room| {
        let facts = room.reply_facts(id)?;
        let owner = current_protocol_session(Some(sender));
        if !facts.iter().any(|f| {
            f.kind == FactKind::Handoff
                && f.event_id == id
                && f.tool.as_deref() == Some(sender)
                && f.target.as_deref() == Some(target)
                && f.from_session_id.as_deref() == Some(owner.from_session_id())
                && !store::handoff_is_protocol_response(f)
        }) {
            return Ok("withheld");
        }
        if prior_receiver_ack(&facts, id, target).is_some() {
            return Ok("acknowledged");
        }
        if facts
            .iter()
            .any(|w| w.kind == FactKind::Wake && w.ref_id.as_deref() == Some(id))
            || !room
                .snapshot()?
                .open_handoffs
                .iter()
                .any(|f| f.event_id == id)
        {
            return Ok("withheld");
        }
        let intent = MessageIntent::Directive;
        let auth = inject_authorization_in(room, sender, target, intent);
        if auth.refusal.is_some() || auth.authority_basis == AuthorityBasis::Unverified {
            return Ok("withheld");
        }
        // Persist before any terminal write. A crash after paste, even before
        // the Wake fact, is ambiguous and must never cause a second paste.
        let marker = room
            .repo_root()
            .join(".rally")
            .join(format!("delivery-{id}.once"));
        match fs::File::create_new(marker) {
            Ok(_) => (),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => return Ok("withheld"),
            Err(err) => return Err(RallyError::io("reserve inbound delivery")(err)),
        }
        let message = MessageContext {
            intent,
            actor_kind: inject_actor_kind(sender),
            caller_session_id: Some(owner.session_id),
            room_seat: auth.room_seat,
            lead_epoch: auth.lead_epoch,
            responsibility: rally_protocol::WorkResponsibility::Unspecified,
            authority_basis: auth.authority_basis,
        };
        let out = command_inject_managed(
            false,
            true,
            false,
            false,
            sender.into(),
            message,
            session,
            Some(id.into()),
            None,
            false,
            10,
            BackendBins::default(),
            None,
        )?;
        let result = &out.body["data"]["inject"];
        Ok(if result["verified_received"] == true {
            "acknowledged"
        } else if matches!(
            result["delivery_state"].as_str(),
            Some("delivered" | "sent_unverified")
        ) {
            "sent_unverified"
        } else {
            "withheld"
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receiver() -> ManagedSession {
        ManagedSession {
            session_id: "agent-4".into(),
            tool: "codex:receiver".into(),
            agent: "codex".into(),
            backend: "tmux".into(),
            tmux_binding: Some(serde_json::from_value(json!({
                "pane": "%1", "pane_pid": "101", "server_pid": "202", "socket": "/tmp/private.sock"
            })).unwrap()),
            ..ManagedSession::default()
        }
    }

    #[test]
    fn enrollment_needs_unique_persistent_tmux_identity() {
        let mut s = receiver();
        assert!(eligible(&s));
        assert_eq!(lease(&s), "sess:managed:agent-4#live");
        let mut sibling = s.clone();
        sibling.session_id = "agent-5".into();
        assert_ne!(lease(&s), lease(&sibling));
        assert!(unique(vec![(1, s.clone()), (2, sibling.clone()), (3, sibling)]).is_empty());
        s.task_scoped = true;
        assert!(!eligible(&s));
        s.task_scoped = false;
        s.daemon_registered = true;
        assert!(!eligible(&s));
        s.daemon_registered = false;
        s.tmux_binding = None;
        assert!(!eligible(&s));
    }

    #[test]
    fn only_recent_prewrite_denials_on_the_original_pane_can_retry() {
        let mut s = receiver();
        let mut wake = Fact {
            kind: FactKind::Wake,
            status: Some("failed".into()),
            evidence: vec![
                retry_binding(&s).unwrap(),
                "transport_error:tmux_socket_denied".into(),
            ],
            created_at: now_string(),
            ..Fact::default()
        };
        assert!(retryable(&wake, &s));
        wake.evidence[1] = "transport_error:tmux_identity_unavailable".into();
        assert!(!retryable(&wake, &s));
        wake.evidence[1] = "transport_error:tmux_input_busy".into();
        assert!(retryable(&wake, &s));
        wake.status = Some("sent_unverified".into());
        assert!(!retryable(&wake, &s));
        wake.status = Some("failed".into());
        wake.created_at = (rally_time::Timestamp::now_utc() - rally_time::Duration::seconds(121))
            .rfc3339_offset();
        assert!(!retryable(&wake, &s));
        wake.created_at = now_string();
        s.session_id = "replacement".into();
        assert!(!retryable(&wake, &s));
    }

    #[test]
    fn inbound_reservations_never_accept_paths_or_unidentified_senders() {
        assert!(valid_id("fact_105_abc"));
        for id in ["fact_../escape", "fact_a/b", "fact_\n", "wake_x"] {
            assert!(!valid_id(id));
        }
        for sender in ["unknown", SYSTEM_TOOL, "codex:receiver", "invalid sender"] {
            assert_eq!(
                deliver(sender, "codex:receiver", "fact_abc", "pin").unwrap(),
                "withheld"
            );
        }
    }
}
