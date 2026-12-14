// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
// SPDX-License-Identifier: Apache-2.0

//! One fixed sender and room per process. Each accepted frame goes through
//! the daemon's verified durable write path, never a pane or remote adapter.
mod messages;
use super::*;
use std::io::{BufRead, Read, Write};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    id: Option<String>,
    subject: String,
    target: Option<String>,
    #[serde(rename = "ref")]
    reference: Option<String>,
}

fn valid_actor(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !matches!(s, SYSTEM_TOOL | "all")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":@._-".contains(&b))
}

fn submit(
    room: &RoomStore,
    tool: &str,
    session: &str,
    frame: Frame,
) -> Result<store::AppendOutcome> {
    if frame.id.is_some() {
        return Err(RallyError::Usage(
            "id applies only to direct messages".into(),
        ));
    }
    if frame.subject.trim().is_empty() {
        return Err(RallyError::Usage("empty subject".into()));
    }
    let (kind, thread_id) = match (&frame.target, &frame.reference) {
        (Some(to), None) if valid_actor(to) && to != tool => (FactKind::Handoff, new_id("room")),
        (None, Some(id)) if !id.is_empty() => {
            let rows = room.facts_by_event_id(id)?;
            let parent = rows
                .iter()
                .find(|p| {
                    p.event_id == *id
                        && p.kind == FactKind::Handoff
                        && p.target.as_deref() == Some(tool)
                })
                .ok_or_else(|| {
                    RallyError::Usage("expected handoff addressed to this tool".into())
                })?;
            (FactKind::Receipt, parent.thread_id.clone())
        }
        _ => {
            return Err(RallyError::Usage(
                "provide one local target or handoff ref".into(),
            ));
        }
    };
    let fact = Fact {
        schema: FACT_SCHEMA.into(),
        event_id: new_id("fact"),
        thread_id,
        kind,
        tool: Some(tool.into()),
        from_session_id: Some(session.into()),
        subject: frame.subject,
        target: frame.target,
        ref_id: frame.reference,
        created_at: now_string(),
        ..Default::default()
    };
    room.append_fact_verified(&fact)
}

pub(super) fn run(args: &[String]) -> Result<()> {
    const HELP: &str = r#"rally local-stream --tool ID [MODE]
Wait for ready, then use one JSON object per line.

  --messages  Send {"id":"m1","target":"peer","subject":"Review"}
              Reply with {"id":"r1","ref":"m1","subject":"Received"}
  --listen [--after SEQ]  Stream addressed events after SEQ (default 0).
  --consume   Process one event at a time. Send {"ack":"EVENT_ID"} after
              handling it. Wait for the saved checkpoint before stopping.
  --receipts  Send {"ref":"m1","timeout_ms":1000} to wait for one reply.
              Requests run in order. Use 0 for a lookup, up to 300000 ms.
              A timeout leaves the message pending.

Without MODE, start the Rally daemon first. Send tracked handoffs with
subject and target, or receipts with subject and ref. Check committed.
Inspect the room before retrying a tracked write if its response was lost."#;
    if matches!(args,[flag] if flag=="--help" || flag=="-h") {
        println!("{HELP}");
        return Ok(());
    }
    let [flag, tool, rest @ ..] = args else {
        return Err(RallyError::Usage(HELP.into()));
    };
    if flag != "--tool" || !valid_actor(tool) {
        return Err(RallyError::Usage(HELP.into()));
    }
    if !rest.is_empty() {
        use messages::Mode;
        let mode = match rest {
            [mode] if mode == "--messages" => Mode::Send,
            [mode] if mode == "--listen" => Mode::Listen(0),
            [mode] if mode == "--receipts" => Mode::Receipts,
            [mode] if mode == "--consume" => Mode::Consume,
            [mode, after, n] if mode == "--listen" && after == "--after" => Mode::Listen(
                n.parse::<i64>()
                    .ok()
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| RallyError::Usage(HELP.into()))?,
            ),
            _ => return Err(RallyError::Usage(HELP.into())),
        };
        return messages::run(tool, mode).map_err(|e| RallyError::Message(e.to_string()));
    }
    let room = RoomStore::open()?;
    if !matches!(room, RoomStore::Routed(_)) {
        return Err(RallyError::Usage(
            "start the local Rally daemon first".into(),
        ));
    }
    let session = current_protocol_session(Some(tool))
        .from_session_id()
        .to_string();
    ensure_presence_tiered_for_session(&room, tool, None, &session)?;
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut emit = |v: serde_json::Value| {
        writeln!(output, "{v}")
            .and_then(|_| output.flush())
            .map_err(RallyError::io("local stream output"))
    };
    emit(serde_json::json!({"ready":true,"tool":tool,"session":session,"room":room.room_id()}))?;
    let mut line = String::new();
    loop {
        line.clear();
        if input
            .by_ref()
            .take(65537)
            .read_line(&mut line)
            .map_err(RallyError::io("local stream input"))?
            == 0
        {
            return Ok(());
        }
        if !line.ends_with('\n') || line.len() > 65536 {
            return Err(RallyError::Usage(
                "incomplete or oversized local frame".into(),
            ));
        }
        let frame = serde_json::from_str(&line).map_err(RallyError::json("local stream frame"))?;
        let result = submit(&room, tool, &session, frame)?;
        emit(serde_json::json!(result))?;
    }
}
