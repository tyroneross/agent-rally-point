// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
// SPDX-License-Identifier: Apache-2.0

//! Repository-local direct messages, separate from assignments. The database
//! owns delivery and replay. The wake file is only a hint after commit.
use super::{Frame, valid_actor};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::time::Duration;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn open(dir: &Path) -> Result<(Connection, std::fs::File)> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(dir) {
        Ok(()) => (),
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && dir.symlink_metadata()?.is_dir() =>
        {
            ()
        }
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
        CREATE INDEX IF NOT EXISTS by_target ON messages(target,seq);",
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
fn page(db: &Connection, tool: &str, cursor: i64) -> Result<Vec<(i64, Value)>> {
    let mut query = db.prepare_cached(
        "SELECT seq,id,sender,subject,reply FROM messages m
      WHERE target=?1 AND seq>?2 AND NOT EXISTS (SELECT 1 FROM messages WHERE reply=m.id)
      ORDER BY seq LIMIT 64",
    )?;
    let rows = query.query_map(params![tool, cursor], |r| {
        let seq = r.get::<_, i64>(0)?;
        let reference = r.get::<_, Option<String>>(4)?;
        let kind = if reference.is_some() {
            "receipt"
        } else {
            "message"
        };
        let item = json!({
            "seq": seq, "event_id": r.get::<_,String>(1)?,
            "from": r.get::<_,String>(2)?, "target": tool,
            "subject": r.get::<_,String>(3)?, "ref": reference, "kind": kind
        });
        Ok((seq, item))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn run(tool: &str, listen: bool, mut cursor: i64) -> Result<()> {
    let root = crate::repo_root()?.join(".rally");
    if !root.join("manifest.json").is_file() {
        return Err("run rally init first".into());
    }
    let dir = root.join("local-messages");
    let (mut db, mut wake) = open(&dir)?;
    let pulse = dir.join("wake");
    let mut out = std::io::stdout().lock();
    let mut emit = |value: Value| -> Result<()> {
        writeln!(out, "{value}")?;
        out.flush()?;
        Ok(())
    };
    if listen {
        let mut watcher = crate::log_watch::LogWatcher::new(&dir, &pulse);
        emit(json!({"ready":true,"tool":tool,"listen":true}))?;
        loop {
            let rows = page(&db, tool, cursor)?;
            let full = rows.len() == 64;
            for (seq, item) in rows {
                emit(item)?;
                cursor = seq;
            }
            if !full {
                watcher.wait(Duration::from_secs(1));
            }
        }
    }
    emit(json!({"ready":true,"tool":tool,"listen":false}))?;
    let mut input = std::io::stdin().lock();
    let mut line = String::new();
    loop {
        line.clear();
        if input.by_ref().take(65537).read_line(&mut line)? == 0 {
            return Ok(());
        }
        if !line.ends_with('\n') || line.len() > 65536 {
            return Err("incomplete or oversized frame".into());
        }
        let frame = serde_json::from_str(&line)?;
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
        emit(result)?;
    }
}
