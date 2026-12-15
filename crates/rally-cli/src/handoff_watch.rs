// SPDX-License-Identifier: Apache-2.0
//! A foreground, sender-authorized transport owner. Never run stored commands.
use super::*;
use std::collections::BTreeMap;

pub(super) struct HandoffWatch {
    sender: String,
    lease: String,
    floor: i64,
    pins: BTreeMap<String, ManagedSession>,
    next: Instant,
    seen: Option<i64>,
    refresh: Instant,
}

impl HandoffWatch {
    pub(super) fn start(args: &WatchArgs) -> Result<Option<Self>> {
        if args.retry_targets.is_empty() {
            return Ok(None);
        }
        let sender = args.tool.as_deref().unwrap_or_default();
        if !args.json
            || args.once
            || args.inbox
            || args.print_launchd
            || args.print_systemd
            || args.on_activity.is_some()
            || args.ack_file.is_some()
            || env::var("RALLY_SESSION_ID")
                .unwrap_or_default()
                .trim()
                .is_empty()
            || sender.is_empty()
            || sender == SYSTEM_TOOL
            || rally_protocol::ledger::validate_agent_id(sender).is_err()
        {
            return Err(RallyError::Usage("--retry-target requires continuous --json watch, --tool and RALLY_SESSION_ID without adapters".into()));
        }
        let runner = BackendRunner::new(Backend::Tmux, BackendBins::default());
        let mut pins = BTreeMap::new();
        for target in &args.retry_targets {
            let InjectTarget::Managed(session) =
                resolve_inject_target(target, &BackendBins::default())?
            else {
                return Err(RallyError::Usage(
                    "retry target must be a managed tmux receiver".into(),
                ));
            };
            if target == sender
                || target != &session.tool
                || session.task_scoped
                || session.daemon_registered
                || session.backend != "tmux"
                || session.tmux_binding.is_none()
                || !matches!(
                    session.agent.as_str(),
                    "codex" | "cursor" | "claude" | "claude_code"
                )
            {
                return Err(RallyError::Usage(
                    "retry target requires an exact persistent tmux receiver ID".into(),
                ));
            }
            runner.live_target(&session)?;
            pins.insert(target.clone(), *session);
        }
        let room = RoomStore::open()?;
        let floor = room.snapshot()?.max_seq;
        room.release_direct_ownership_for_daemon_handover()?;
        drop(room);
        let lease = current_protocol_session(Some(sender))
            .from_session_id()
            .to_owned();
        println!(
            "{}",
            json!({"event":"retry_ready","after_seq":floor,"targets":pins.keys().collect::<Vec<_>>() })
        );
        Ok(Some(Self {
            sender: sender.into(),
            lease,
            floor,
            pins,
            next: Instant::now(),
            seen: None,
            refresh: Instant::now(),
        }))
    }

    // The room projection survives skipped events and long sender turns. Read
    // it at most once a second, including while a draft is blocking delivery.
    pub(super) fn tick(&mut self, seq: i64) -> Result<()> {
        if Instant::now() < self.next || (self.seen == Some(seq) && Instant::now() < self.refresh) {
            return Ok(());
        }
        self.next = Instant::now() + Duration::from_secs(1);
        let room = RoomStore::open()?;
        let mut open = room.snapshot()?.open_handoffs;
        open.sort_by_key(|f| f.seq);
        let mut work = Vec::new();
        let mut occupied = std::collections::BTreeSet::new();
        for f in open {
            let Some(target) = f.target.as_deref() else {
                continue;
            };
            let Some(session) = self.pins.get(target) else {
                continue;
            };
            if f.seq <= self.floor
                || f.tool.as_deref() != Some(&self.sender)
                || f.from_session_id.as_deref() != Some(&self.lease)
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
            let Some(wake) = wakes.last() else { continue };
            if matches!(
                wake.status.as_deref(),
                Some("sent_unverified" | "delivered")
            ) {
                occupied.insert(target.to_owned());
                continue;
            }
            if wakes.len() != 1
                || wake.status.as_deref() != Some("failed")
                || !wake
                    .evidence
                    .iter()
                    .any(|e| e == "transport_error:tmux_socket_denied")
                || !retry_binding(session).is_some_and(|b| wake.evidence.contains(&b))
                || !chrono::DateTime::parse_from_rfc3339(&wake.created_at)
                    .is_ok_and(|t| (0..120).contains(&(Utc::now().timestamp() - t.timestamp())))
            {
                continue;
            }
            occupied.insert(target.to_owned());
            work.push((session, f.event_id, wake.event_id.clone()));
        }
        room.release_direct_ownership_for_daemon_handover()?;
        drop(room);
        let runner = BackendRunner::new(Backend::Tmux, BackendBins::default());
        self.seen = work.is_empty().then_some(seq);
        self.refresh = Instant::now() + Duration::from_secs(15);
        for (session, id, wake) in work {
            let Ok(target) = runner.live_target(session) else {
                continue;
            };
            let Ok(screen) = runner.capture(&target, 0) else {
                continue;
            };
            if !retry_input_idle(&session.agent, &screen) {
                continue;
            }
            // Re-enter normal authorization, lease, receipt, binding and
            // exclusive reservation checks immediately before transport.
            let mut args =
                handoff_inject_args(&self.sender, &session.tool, &id, BackendBins::default());
            args.retry_wake = Some(wake);
            let owner = RoomStore::open()?;
            let result = command_inject(args);
            owner.release_direct_ownership_for_daemon_handover()?;
            drop(owner);
            let state = result
                .as_ref()
                .ok()
                .and_then(|out| out.body["data"]["inject"]["wake_intent"]["status"].as_str())
                .unwrap_or("withheld");
            println!(
                "{}",
                json!({"event":"handoff_retry","handoff":id,"target":session.tool,"status":state})
            );
        }
        Ok(())
    }
}
