// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
// SPDX-License-Identifier: Apache-2.0

//! A callback is a notification, never an execution receipt. Detection advances
//! immediately. A separate range stays pending until the adapter can run.
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub(super) const ORIGIN: &str = "RALLY_WATCH_ORIGIN";

// Only descendants of this adapter inherit its nonce. Bind the marker to the
// unique ID so copying a public suffix onto a different ID cannot silence it.
// This is loop suppression only. It never alters session or claim authority.
fn tag(origin: &str, id: &str) -> String {
    let digest = Sha256::new()
        .chain_update(origin)
        .chain_update(id)
        .finalize();
    format!(
        "{:x}",
        u128::from_be_bytes(digest[..16].try_into().unwrap())
    )
}

fn tagged(origin: &str, id: &str) -> bool {
    id.rsplit_once("_w")
        .is_some_and(|(base, suffix)| tag(origin, base) == suffix)
}

pub(super) fn mark(id: String) -> String {
    match std::env::var(ORIGIN) {
        Ok(origin) if uuid::Uuid::parse_str(&origin).is_ok() => {
            format!("{id}_w{}", tag(&origin, &id))
        }
        _ => id,
    }
}

pub(super) struct Delivery {
    pub origin: String,
    tail: Option<super::store::WatchTail>,
    completed_through: i64,
    pending: Option<(i64, i64)>,
    ready: Option<Instant>,
}

impl Delivery {
    pub fn new() -> Self {
        Self {
            origin: String::new(),
            pending: None,
            tail: None,
            completed_through: 0,
            ready: None,
        }
    }
    fn own_range(&self, root: &Path, from: i64, to: i64) -> bool {
        to <= self.completed_through
            && self.pending.is_none()
            && self.tail.as_ref().is_some_and(|tail| {
                tail.all_match(root, from, to, |id| tagged(&self.origin, id)) == Some(true)
            })
    }

    pub fn observe(&mut self, root: &Path, from: i64, to: i64) -> bool {
        if self.own_range(root, from, to) {
            return false;
        }
        self.pending.get_or_insert((from, to)).1 = to;
        true
    }
    pub fn wait(&self, ceiling: Duration) -> Duration {
        match (self.pending, self.ready) {
            (Some(_), Some(at)) => ceiling.min(at.saturating_duration_since(Instant::now())),
            _ => ceiling,
        }
    }
    pub fn throttled(&self) -> bool {
        self.ready.is_some_and(|at| Instant::now() < at)
    }
    pub fn take_ready(&mut self, log: &Path) -> Option<(i64, i64)> {
        if self.throttled() {
            return None;
        }
        let range = self.pending.take()?;
        self.origin = uuid::Uuid::new_v4().to_string();
        self.tail = super::store::WatchTail::capture(log);
        Some(range)
    }
    pub fn finished(&mut self, root: &Path, to: i64, through: i64) -> i64 {
        // A long-lived descendant may inherit the marker. Never suppress
        // anything committed after this invocation completed.
        self.completed_through = through;
        self.ready = Some(Instant::now() + super::WATCH_ON_ACTIVITY_MIN_PERIOD);
        if through > to && self.own_range(root, to, through) {
            through
        } else {
            to
        }
    }
}

/// One writer per room, actor and command. Keep command text out of the file.
/// The sequence preceding an unseen or throttled range remains the checkpoint.
/// Reserve each attempted range before launching the adapter so a crash with
/// uncertain effects cannot turn into an automatic second invocation.
pub(super) struct Checkpoint {
    _lease: std::fs::File,
    path: std::path::PathBuf,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Position {
    pub through: i64,
    pub attempting: Option<(i64, String)>,
}

impl Position {
    /// Only the crash path needs to inspect the old log. A concurrent writer
    /// or any uncertainty keeps that new range eligible for notification.
    pub fn resume_after_interruption(&self, log: &Path, head: i64) -> i64 {
        if let Some((_, origin)) = &self.attempting
            && head > self.through
            && super::store::WatchTail::default()
                .all_match(log, self.through, head, |id| tagged(origin, id))
                == Some(true)
        {
            return head;
        }
        self.through
    }
}

impl Checkpoint {
    pub fn open(
        dir: &Path,
        tool: Option<&str>,
        command: &str,
        head: i64,
    ) -> crate::Result<(Self, Position)> {
        use crate::RallyError;
        use std::fs;
        fs::create_dir_all(dir).map_err(RallyError::io("create watcher directory"))?;
        let key = Sha256::new()
            .chain_update(tool.unwrap_or_default())
            .chain_update([0])
            .chain_update(command)
            .finalize();
        let path = dir.join(format!("watch-delivery-{key:x}.json"));
        let lease = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))
            .map_err(RallyError::io("open delivery lease"))?;
        lease.try_lock().map_err(|err| {
            RallyError::Message(format!(
                "Cannot take delivery lease for this callback. Check for another watcher ({err})"
            ))
        })?;
        let checkpoint = Self {
            _lease: lease,
            path,
        };
        let position = match fs::read(&checkpoint.path) {
            Ok(bytes) => serde_json::from_slice::<Position>(&bytes)
                .map_err(RallyError::json("read watch delivery checkpoint"))?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                checkpoint.save(head, None)?;
                Position {
                    through: head,
                    attempting: None,
                }
            }
            Err(err) => return Err(RallyError::io("read watch delivery checkpoint")(err)),
        };
        if position.through < 0
            || position.through > head
            || position.attempting.as_ref().is_some_and(|(seq, origin)| {
                *seq < 0 || *seq >= position.through || uuid::Uuid::parse_str(origin).is_err()
            })
        {
            return Err(RallyError::Message(format!(
                "Check the room log and reconcile the inbox before resetting {}",
                checkpoint.path.display()
            )));
        }
        Ok((checkpoint, position))
    }

    pub fn save(&self, through: i64, attempting: Option<(i64, String)>) -> crate::Result<()> {
        use crate::RallyError;
        use std::{fs, io::Write};
        let bytes = serde_json::to_vec(&Position {
            through,
            attempting,
        })
        .map_err(RallyError::json("serialize watch delivery checkpoint"))?;
        let tmp = self
            .path
            .with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .map_err(RallyError::io("create watch delivery checkpoint"))?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .and_then(|_| fs::rename(&tmp, &self.path))
            .map_err(|err| {
                let _ = fs::remove_file(&tmp);
                RallyError::io("replace watch delivery checkpoint")(err)
            })
    }
}
