// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
// SPDX-License-Identifier: Apache-2.0

//! Repository-local direct messages, separate from assignments. The database
//! owns delivery and replay. The wake file is only a hint after commit.
use super::{Frame, valid_actor};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn open(dir: &Path) -> Result<(Connection, std::fs::File)> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(dir) {
        Ok(()) => (),
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && dir.symlink_metadata()?.is_dir() => {}
        Err(e) => return Err(e.into()),
    }
    let pulse = dir.join("wake");
    let mut opts = std::fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, libc::O_NOFOLLOW);
    let wake = opts.create(true).write(true).truncate(false).open(&pulse)?;
    // Serialize setup as well as writes. Concurrent journal-mode changes
    // can fail immediately instead of honoring SQLite's busy timeout.
    wake.lock()?;
    let db = Connection::open_with_flags(
        dir.join("inbox.sqlite"),
        OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
        PRAGMA synchronous=FULL;
        CREATE TABLE IF NOT EXISTS messages (
          seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,
          sender TEXT NOT NULL, target TEXT NOT NULL, subject TEXT NOT NULL,
          reply TEXT UNIQUE REFERENCES messages(id));
        CREATE INDEX IF NOT EXISTS by_target ON messages(target,seq);
        CREATE TABLE IF NOT EXISTS consumer_progress(
          tool TEXT PRIMARY KEY, seq INTEGER NOT NULL);",
    )?;
    wake.unlock()?;
    Ok((db, wake))
}

fn send(db: &mut Connection, tool: &str, frame: Frame) -> Result<Value> {
    let id = frame.id.ok_or("supply a unique id for retry safety")?;
    if !valid_actor(&id) || frame.subject.trim().is_empty() {
        return Err("invalid id or empty subject".into());
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let target = match (frame.target, frame.reference.as_deref()) {
        (Some(to), None) if valid_actor(&to) && to != tool => to,
        (None, Some(parent)) => tx
            .query_row(
                "SELECT sender FROM messages WHERE id=?1 AND target=?2 AND reply IS NULL",
                params![parent, tool],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .ok_or("missing or misaddressed message")?,
        _ => return Err("expected a target or message ref".into()),
    };
    let fields = params![id, tool, target, frame.subject, frame.reference];
    let inserted = tx.execute(
        "INSERT INTO messages(id,sender,target,subject,reply)
         VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO NOTHING",
        fields,
    )?;
    let seq: i64 = tx.query_row(
        "SELECT seq FROM messages WHERE id=?1 AND sender=?2 AND target=?3 AND subject=?4 AND reply IS ?5",
        fields,
        |r| r.get(0),
    ).optional()?.ok_or("id was already used for another message")?;
    tx.commit()?;
    Ok(
        json!({"committed":true,"replayed":inserted==0,"seq":seq,"event_id":id,"ref":frame.reference}),
    )
}

// Drain in bounded pages. Release the read transaction before writing stdout,
// so a blocked consumer cannot pin the WAL or stall another reader.
fn page(db: &Connection, tool: &str, cursor: i64, limit: usize) -> Result<Vec<(i64, Value)>> {
    let mut query = db.prepare_cached(
        "SELECT seq,id,sender,subject,reply,target FROM messages m
      WHERE target=?1 AND seq>?2 AND NOT EXISTS (SELECT 1 FROM messages WHERE reply=m.id)
      ORDER BY seq LIMIT ?3",
    )?;
    let rows = query.query_map(params![tool, cursor, limit as i64], event)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn event(r: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, Value)> {
    let seq = r.get::<_, i64>(0)?;
    let reference = r.get::<_, Option<String>>(4)?;
    let kind = if reference.is_some() {
        "receipt"
    } else {
        "message"
    };
    let item = json!({
        "seq": seq, "event_id": r.get::<_,String>(1)?,
        "from": r.get::<_,String>(2)?, "target": r.get::<_,String>(5)?,
        "subject": r.get::<_,String>(3)?, "ref": reference, "kind": kind
    });
    Ok((seq, item))
}

pub(super) enum Mode {
    Send,
    Listen(i64),
    Receipts,
    Consume,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    #[serde(rename = "ref")]
    id: String,
    timeout_ms: u32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Ack {
    ack: String,
}

fn read_frame<T: serde::de::DeserializeOwned>(input: &mut impl BufRead) -> Result<Option<T>> {
    let mut line = String::new();
    if input.by_ref().take(65537).read_line(&mut line)? == 0 {
        return Ok(None);
    }
    if !line.ends_with('\n') || line.len() > 65536 {
        return Err("incomplete or oversized frame".into());
    }
    Ok(Some(serde_json::from_str(&line)?))
}

// An exact wait never advances the replay cursor, even for an old receipt.
fn receipt(
    db: &Connection,
    tool: &str,
    w: Wait,
    watcher: &mut crate::log_watch::LogWatcher,
) -> Result<Value> {
    let start = Instant::now();
    let timeout = Duration::from_millis(w.timeout_ms.into());
    if !valid_actor(&w.id) || w.timeout_ms > 300_000 {
        return Ok(
            json!({"kind":"error","ref":w.id,"error":"invalid id or timeout above 300000 ms"}),
        );
    }
    let Some(peer) = db
        .query_row(
            "SELECT target FROM messages WHERE id=?1 AND sender=?2 AND reply IS NULL",
            params![w.id, tool],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(json!({"kind":"error","ref":w.id,"error":"unknown outgoing message"}));
    };
    let mut query = db.prepare_cached(
        "SELECT seq,id,sender,subject,reply,target FROM messages
         WHERE reply=?1 AND target=?2 AND sender=?3",
    )?;
    loop {
        if let Some((_, item)) = query
            .query_row(params![w.id, tool, peer], event)
            .optional()?
        {
            return Ok(item);
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Ok(json!({"kind":"timeout","ref":w.id}));
        }
        watcher.wait(remaining.min(Duration::from_secs(1)));
    }
}

// Only managed consumers compete for this lock. Passive listeners can still
// observe the inbox. The OS releases the lease on process exit.
fn consumer(dir: &Path, db: &Connection, tool: &str) -> Result<(std::fs::File, i64)> {
    let mut opts = std::fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, libc::O_NOFOLLOW);
    let path = dir.join(format!("consumer-{:x}", Sha256::digest(tool)));
    let lease = opts.create(true).write(true).truncate(false).open(path)?;
    lease.try_lock()?;

    let seq = db
        .query_row(
            "SELECT seq FROM consumer_progress WHERE tool=?1",
            [tool],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    Ok((lease, seq))
}

#[cfg(unix)]
fn disconnected() -> bool {
    let mut fd = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one initialized pollfd is valid for the duration of this
    // nonblocking call. No input is read while the consumer is idle.
    let ready = unsafe { libc::poll(&mut fd, 1, 0) };
    ready > 0 && fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

pub(super) fn run(tool: &str, mode: Mode) -> Result<()> {
    let root = crate::repo_root()?.join(".rally");
    if !root.join("manifest.json").is_file() {
        return Err("run rally init first".into());
    }
    let dir = root.join("local-messages");
    let (mut db, mut wake) = open(&dir)?;
    let pulse = dir.join("wake");
    let mut out = std::io::stdout().lock();
    let mut emit = |value: &Value| -> Result<()> {
        writeln!(out, "{value}")?;
        out.flush()?;
        Ok(())
    };
    if matches!(mode, Mode::Receipts) {
        let mut watcher = crate::log_watch::LogWatcher::new(&dir, &pulse);
        let mut input = std::io::stdin().lock();
        emit(&json!({"ready":true,"tool":tool,"receipts":true}))?;
        while let Some(w) = read_frame::<Wait>(&mut input)? {
            emit(&receipt(&db, tool, w, &mut watcher)?)?;
        }
        return Ok(());
    }
    if !matches!(mode, Mode::Send) {
        let (_lease, mut cursor) = match mode {
            Mode::Listen(seq) => (None, seq),
            Mode::Consume => {
                let (lease, seq) = consumer(&dir, &db, tool)?;
                (Some(lease), seq)
            }
            _ => unreachable!(),
        };
        let managed = matches!(mode, Mode::Consume);
        let mut watcher = crate::log_watch::LogWatcher::new(&dir, &pulse);
        let mut input = std::io::stdin().lock();
        if managed {
            emit(&json!({"ready":true,"tool":tool,"consume":true,"after":cursor}))?
        } else {
            emit(&json!({"ready":true,"tool":tool,"listen":true}))?
        }
        loop {
            let limit = if managed { 1 } else { 64 };
            let rows = page(&db, tool, cursor, limit)?;
            #[cfg(unix)]
            if managed && rows.is_empty() && disconnected() {
                return Ok(());
            }
            let full = rows.len() == limit;
            for (seq, item) in rows {
                emit(&item)?;
                if managed {
                    let Some(ack) = read_frame::<Ack>(&mut input)? else {
                        return Err("input closed before ack".into());
                    };
                    let id = &item["event_id"];
                    if id.as_str() != Some(ack.ack.as_str()) {
                        return Err("ack must match the outstanding event".into());
                    }
                    wake.lock()?;
                    let saved = db.execute(
                        "INSERT INTO consumer_progress(tool,seq) VALUES(?1,?2)
                         ON CONFLICT(tool) DO UPDATE SET seq=excluded.seq",
                        params![tool, seq],
                    );
                    wake.unlock()?;
                    saved?;
                    emit(&json!({"ack":id,"after":seq}))?;
                }
                cursor = seq;
            }
            if !full {
                watcher.wait(Duration::from_secs(1));
            }
        }
    }
    emit(&json!({"ready":true,"tool":tool,"listen":false}))?;
    let mut input = std::io::stdin().lock();
    while let Some(frame) = read_frame::<Frame>(&mut input)? {
        // SQLite retries writer contention using increasing sleeps. Queue
        // writers in the kernel instead. Never hold the lock across pipe I/O.
        wake.lock()?;
        let result = send(&mut db, tool, frame);
        wake.unlock()?;
        let result = result?;
        // A failed hint must never turn a committed message into a failed send.
        use std::io::Seek;
        if wake.rewind().and_then(|_| wake.write_all(b"1")).is_err() {
            eprintln!("wake failed, receiver will reconcile on its next poll");
        }
        emit(&result)?;
    }
    Ok(())
}
