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
    pub fn observe(&mut self, root: &Path, from: i64, to: i64) -> bool {
        if to <= self.completed_through
            && self.pending.is_none()
            && self.tail.as_ref().is_some_and(|tail| {
                tail.all_match(root, from, to, |id| {
                    id.rsplit_once("_w")
                        .is_some_and(|(base, suffix)| tag(&self.origin, base) == suffix)
                }) == Some(true)
            })
        {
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
    pub fn finished(&mut self, through: i64) {
        // A long-lived descendant may inherit the marker. Never suppress
        // anything committed after this invocation completed.
        self.completed_through = through;
        self.ready = Some(Instant::now() + super::WATCH_ON_ACTIVITY_MIN_PERIOD);
    }
}
