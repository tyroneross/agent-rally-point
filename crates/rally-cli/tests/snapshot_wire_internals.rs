// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Direct-vs-routed behaviour parity for the six `#[serde(skip)]` snapshot
//! projections (design audit D1 and D6).
//!
//! # What was wrong
//!
//! `RoomSnapshot::{content_max_seq, last_activity_ts, pending_wakes,
//! open_obligations, stale_authors, author_last_seen}` are `#[serde(skip)]` so
//! they stay out of the public room JSON. The daemon serialized the snapshot
//! with the same impl, so routing also dropped them — and three behaviours
//! changed depending on whether `rallyd` happened to be running:
//!
//! 1. **Ranking.** `apply_budget` demotes items whose author is in
//!    `stale_authors`. Empty over the wire means nothing is ever demoted, so the
//!    SAME ledger composes into a different room.
//! 2. **Read checkpoints.** `next` passes `content_max_seq` to
//!    `maybe_append_read_checkpoint`, which coalesces at `read_seq <= last`. A
//!    routed caller passed 0, so no checkpoint was ever written and its read
//!    position never advanced.
//! 3. **Wake coalescing.** `append_next_wake_intent` looks for a matching entry
//!    in `pending_wakes` before appending. Empty means the guard never matches,
//!    so a routed caller appends a DUPLICATE wake intent on every poll. The
//!    list now rides only the caller-scoped reply `next` fetches; unscoped
//!    replies clear it on purpose (see the wake-flood test below).
//! 4. **Global status age.** `status_global` reads `last_activity_ts` from the
//!    snapshot. Empty over the wire makes an active room look timestamp-less.
//!
//! `open_obligations` and `author_last_seen` joined the list after these tests
//! were written and ride the same side channel. Neither has a routed-behaviour
//! test HERE: `open_obligations` is covered by
//! `store::obligation_projection_tests::open_obligations_use_bounded_target_transport_with_exact_counts`
//! and by `tests/user_journey.rs`, and `author_last_seen` by the destructive-
//! reclaim tests. Named so the count and the coverage do not silently diverge
//! again.
//!
//! # Why these tests are shaped this way
//!
//! Each assertion is made on **observable ledger or CLI output**, never on the
//! wire helpers directly. A test that called `store::snapshot_to_wire_value`
//! would stay green if the daemon stopped calling it — the exact
//! control-not-on-the-path failure the root-cause register names as its closing
//! question. Here the only way to satisfy the assertions is for the real
//! `rallyd` reply path to carry the fields.
//!
//! # What these tests do NOT cover
//!
//! * Parity is asserted for ONE stale author and ONE live author. It does not
//!   establish that the relevance model itself is right — only that both modes
//!   run the same one.
//! * Daemon/client build compatibility is a separate transport contract. These
//!   tests require the daemon they start to exercise the current binary.

#![cfg(unix)]
#![allow(clippy::zombie_processes)]

use rally_time::TimestampExt as _;
#[path = "../../test-support/temp_root.rs"]
mod temp_root;
use temp_root::TempRoot;

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const SIGTERM: i32 = 15;

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Liveness window used by every test here: cadence 300 s × 1 miss + 0 grace.
/// An author whose newest fact is older than this is `stale_authors` material.
const CADENCE_SECS: &str = "300";

/// Watchdog budget for every command here, raised from the 3 s default.
///
/// NOT a masking of the cost problem the register tracks as RC-058: a first
/// `say` into a fresh room measures ~1.7 s on a quiet machine, which leaves no
/// headroom under a loaded test harness, and a suite that fails on machine load
/// certifies nothing. The cost itself is a separate open entry.
const WATCHDOG_MS: &str = "30000";

/// How far back the stale author's only fact is dated. Comfortably past the
/// 300 s window, so a slow test run cannot drift it back inside.
const STALE_AGE_SECS: i64 = 3_600;

/// How far back the LIVE author's risk is dated. Older than the stale author's
/// risk on purpose: without the demotion the stale author's item ranks HIGHER
/// (it is newer), and with it the order flips. That inversion is what makes the
/// omission set discriminating rather than incidental.
const LIVE_RISK_AGE_SECS: i64 = 5_400;

struct Room {
    cwd: PathBuf,
    home: PathBuf,
    _roots: Vec<TempRoot>,
}

impl Room {
    fn new(name: &str) -> Self {
        let cwd = TempRoot::new(&format!("swi-{name}-cwd"));
        let home = TempRoot::new(&format!("swi-{name}-home"));
        fs::create_dir_all(cwd.join(".git")).unwrap();
        fs::create_dir_all(cwd.join(".rally")).unwrap();
        fs::create_dir_all(&home).unwrap();
        Self {
            cwd: cwd.to_path_buf(),
            home: home.to_path_buf(),
            _roots: vec![cwd, home],
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&self.cwd)
            .env("HOME", &self.home)
            .env("RALLY_HOOKS", "off")
            .env("RALLY_GLOBAL_INDEX", "1")
            .env("RALLY_DEFAULT_CADENCE_SECS", CADENCE_SECS)
            .env("RALLY_MISS_MULTIPLIER", "1")
            .env("RALLY_HOOK_TIMEOUT_MS", WATCHDOG_MS)
            .args(args)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        let body = if out.stdout.is_empty() {
            &out.stderr
        } else {
            &out.stdout
        };
        serde_json::from_slice(body).unwrap_or_else(|e| {
            panic!(
                "cmd {args:?} did not emit JSON ({e})\nstderr: {}\nstdout: {}",
                String::from_utf8_lossy(&out.stderr),
                String::from_utf8_lossy(&out.stdout),
            )
        })
    }

    fn say_risk(&self, tool: &str, subject: &str) -> String {
        let v = self.json(&[
            "say",
            "risk",
            "--tool",
            tool,
            "--subject",
            subject,
            "--json",
        ]);
        assert_eq!(v["ok"], Value::Bool(true), "say risk: {v}");
        v["data"]["say"]["fact"]["event_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn log_dir(&self) -> PathBuf {
        self.cwd.join(".rally").join("log")
    }

    fn segments(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(self.log_dir()) else {
            return Vec::new();
        };
        entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .collect()
    }

    /// Every fact currently in the room's live segments.
    fn ledger_facts(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for seg in self.segments() {
            let Ok(text) = fs::read_to_string(&seg) else {
                continue;
            };
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                if let Ok(v) = serde_json::from_str::<Value>(line)
                    && let Some(payload) = v.get("payload")
                {
                    out.push(payload.clone());
                }
            }
        }
        out
    }

    fn count_kind_by_tool(&self, kind: &str, tool: &str) -> usize {
        self.ledger_facts()
            .iter()
            .filter(|f| f["kind"] == kind)
            .filter(|f| f["tool"] == tool || f["target"] == tool)
            .count()
    }

    /// Rewrite `payload.created_at` for the facts selected by `select`, dating
    /// them `age_secs` in the past.
    ///
    /// Backdating is how a liveness verdict is made deterministic without
    /// sleeping through a real window: `heartbeat_age` is the age of a tool's
    /// highest-seq fact, and the projection is pure over the fact slice.
    fn backdate(&self, age_secs: i64, select: impl Fn(&Value) -> bool) {
        let stamp = rfc3339_secs_ago(age_secs);
        for seg in self.segments() {
            let Ok(text) = fs::read_to_string(&seg) else {
                continue;
            };
            let mut rewritten = String::with_capacity(text.len());
            for line in text.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                let mut v: Value = match serde_json::from_str(line) {
                    Ok(v) => v,
                    Err(_) => {
                        rewritten.push_str(line);
                        rewritten.push('\n');
                        continue;
                    }
                };
                if select(&v["payload"]) {
                    v["payload"]["created_at"] = Value::String(stamp.clone());
                }
                rewritten.push_str(&serde_json::to_string(&v).unwrap());
                rewritten.push('\n');
            }
            fs::write(&seg, rewritten).unwrap();
        }
    }

    /// Drop the SQLite projection and its caches so the next read rebuilds them
    /// from the segments.
    ///
    /// `DirectRoomStore::facts` reconciles segments into `facts.db` by event id
    /// and skips ids it already holds, so editing a segment line in place does
    /// NOT change what a read returns. Removing the derived files is the
    /// product's own recovery path — the same one `facts_from_db_with_query_recovery`
    /// takes on a malformed database.
    fn reimport_segments(&self) {
        let rally = self.cwd.join(".rally");
        for name in [
            "facts.db",
            "facts.db-wal",
            "facts.db-shm",
            ".reconcile-cache.json",
            "snapshot.cache.json",
        ] {
            fs::remove_file(rally.join(name)).ok();
        }
    }
}

fn rfc3339_secs_ago(secs: i64) -> String {
    let now = rally_time::Timestamp::now_utc() - rally_time::Duration::seconds(secs);
    now.utc_seconds()
}

/// A live `rally daemon serve` bound to a room. SIGTERM + reap on Drop.
struct Daemon {
    child: Child,
    addr: PathBuf,
    stopped: bool,
}

impl Daemon {
    /// Starts the current test binary's daemon or fails the test with its log.
    /// A green routed-path test must prove that the daemon actually ran.
    fn start(room: &Room) -> Result<Self, String> {
        let log_path = room.cwd.join(".rally").join("rallyd-serve.log");
        let log = fs::File::create(&log_path)
            .map_err(|e| format!("create {}: {e}", log_path.display()))?;
        let child = Command::new(env!("CARGO_BIN_EXE_rally"))
            .current_dir(&room.cwd)
            .env("HOME", &room.home)
            .env("RALLY_HOOKS", "off")
            .env("RALLY_GLOBAL_INDEX", "1")
            .env("RALLY_DEFAULT_CADENCE_SECS", CADENCE_SECS)
            .env("RALLY_MISS_MULTIPLIER", "1")
            .env("RALLY_HOOK_TIMEOUT_MS", WATCHDOG_MS)
            .args(["daemon", "serve", "--idle-exit-secs", "180"])
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .map_err(|e| format!("spawn rallyd: {e}"))?;
        let mut d = Daemon {
            child,
            addr: room.cwd.join(".rally").join("rallyd.sock.addr"),
            stopped: false,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if d.addr.exists() && room.run(&["daemon", "status", "--json"]).status.success() {
                return Ok(d);
            }
            if let Ok(Some(status)) = d.child.try_wait() {
                d.stopped = true;
                let log = fs::read_to_string(&log_path).unwrap_or_default();
                return Err(format!(
                    "rallyd exited before becoming ready ({status}); log:\n{log}"
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
        d.stop();
        let log = fs::read_to_string(&log_path).unwrap_or_default();
        Err(format!(
            "rallyd did not become ready within 20s; log:\n{log}"
        ))
    }

    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        // SAFETY: `kill(2)` on our own spawned child.
        unsafe {
            kill(self.child.id() as i32, SIGTERM);
        }
        let _ = self.child.wait();
        // The socket pointer must be gone before a later command is expected to
        // take the DIRECT path; otherwise "direct" is a claim, not a fact.
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.addr.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        fs::remove_file(&self.addr).ok();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Seed a room with one stale-authored risk and one live-authored risk.
///
/// Returns `(stale_risk_id, live_risk_id)`.
///
/// No command runs after `reimport_segments`: the first READ rebuilds the
/// SQLite projection from the segments, and only `live-peer`'s presence fact is
/// left at wall-clock now, which is what makes it the live author.
fn seed_two_authors(room: &Room) -> (String, String) {
    // Long subjects so the two risks dominate the budget and a tight ceiling
    // has to choose between them.
    let filler = "x".repeat(220);
    let stale_id = room.say_risk("stale-peer", &format!("stale author risk {filler}"));
    let live_id = room.say_risk("live-peer", &format!("live author risk {filler}"));
    // live-peer's heartbeat is the age of its HIGHEST-SEQ fact, so it needs one
    // that outlives the backdating below. A short artifact costs a few dozen
    // bytes of budget and keeps the author demonstrably live.
    let v = room.json(&[
        "say",
        "artifact",
        "--tool",
        "live-peer",
        "--subject",
        "still here",
        "--json",
    ]);
    assert_eq!(v["ok"], Value::Bool(true), "live-peer heartbeat: {v}");

    // Everything stale-peer ever wrote, including its presence: its newest fact
    // IS its heartbeat.
    room.backdate(STALE_AGE_SECS, |f| f["tool"] == "stale-peer");
    // live-peer's RISK only. Its heartbeat artifact stays at now, so the author
    // is live while its item is the older of the two.
    let live_risk = live_id.clone();
    room.backdate(LIVE_RISK_AGE_SECS, move |f| {
        f["event_id"] == live_risk.as_str()
    });
    room.reimport_segments();

    (stale_id, live_id)
}

/// Seed a room with two ordinary peers and no timestamp surgery.
///
/// The checkpoint and wake tests do not need a staleness verdict, so they do not
/// pay for the SQLite reimport.
fn seed_plain(room: &Room) {
    room.say_risk("peer-one", "first risk");
    room.say_risk("peer-two", "second risk");
}

fn latest_fact_timestamp(room: &Room) -> String {
    room.ledger_facts()
        .into_iter()
        .max_by_key(|fact| fact["seq"].as_i64().unwrap_or_default())
        .and_then(|fact| fact["created_at"].as_str().map(str::to_string))
        .expect("seeded room must contain a timestamped fact")
}

fn status_last_activity(room: &Room) -> String {
    let status = room.json(&["status", "--global", "--json"]);
    let canonical = fs::canonicalize(&room.cwd).unwrap_or_else(|_| room.cwd.clone());
    status["data"]["status"]["repos"]
        .as_array()
        .and_then(|repos| {
            repos.iter().find(|repo| {
                repo["repo"]
                    .as_str()
                    .is_some_and(|path| Path::new(path) == canonical)
            })
        })
        .and_then(|repo| repo["last_activity_ts"].as_str())
        .unwrap_or_else(|| panic!("global status omitted last_activity_ts: {status}"))
        .to_string()
}

fn assert_no_wire_internals(value: &Value, surface: &str) {
    let json = serde_json::to_string(value).expect("serialize public JSON");
    assert!(
        !json.contains("\"__internals\""),
        "{surface} leaked the daemon-only __internals side-channel: {json}"
    );
}

/// Assert the seeded room is actually in the state the D1 assertion needs.
///
/// Written because the first version of this file passed WITHOUT it, and for the
/// wrong reason: the backdating never reached the read path, both risks carried
/// the same timestamp, and the omission was decided by the seq tie-break — which
/// is identical in both modes, so the parity assertion held while proving
/// nothing. The premise is now checked rather than assumed.
fn assert_ranking_premise(room: &Room, stale_id: &str, live_id: &str) {
    let v = room.json(&["room", "--json", "--budget-bytes", "1000000"]);
    let risks = v["data"]["room"]["current_risks"].as_array().cloned();
    let risks = risks.expect("room must expose current_risks");
    let at = |id: &str| -> String {
        risks
            .iter()
            .find(|f| f["event_id"] == id)
            .and_then(|f| f["created_at"].as_str())
            .unwrap_or_else(|| panic!("risk {id} missing from the room: {v}"))
            .to_string()
    };
    let stale_at = at(stale_id);
    let live_at = at(live_id);
    assert!(
        stale_at > live_at,
        "premise: the STALE author's risk must be the NEWER of the two, so that \
         recency alone would rank it first and only the stale-author demotion can \
         reverse that. stale={stale_at} live={live_at} — backdating did not reach \
         the read path."
    );

    let squads = v["data"]["room"]["squads"].as_array().cloned().unwrap();
    let status = |tool: &str| -> String {
        squads
            .iter()
            .find(|s| s["tool"] == tool)
            .and_then(|s| s["status"].as_str())
            .unwrap_or("missing")
            .to_string()
    };
    assert_eq!(
        status("live-peer"),
        "active",
        "premise: live-peer must be inside the liveness window"
    );
    assert_ne!(
        status("stale-peer"),
        "active",
        "premise: stale-peer must be outside the liveness window"
    );
}

/// The ordered event ids emitted in `current_risks`, plus whatever the
/// composition block says was omitted from that bucket.
fn risk_composition(room: &Room, budget: usize) -> (Vec<String>, Vec<String>) {
    let budget = budget.to_string();
    let v = room.json(&["room", "--json", "--budget-bytes", &budget]);
    assert_eq!(v["ok"], Value::Bool(true), "room: {v}");
    let emitted = v["data"]["room"]["current_risks"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| f["event_id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let omitted = v["data"]["room"]["composition"]["buckets"]["current_risks"]["omitted_ids"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| f.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    (emitted, omitted)
}

/// D1 — the same ledger must compose into the same room in both modes.
///
/// The room is seeded ONCE and read twice: routed first (with the daemon up),
/// then direct (after it is down and its socket pointer is gone). Same segment
/// bytes, same event ids, so the comparison is exact rather than structural.
///
/// A budget SWEEP rather than one number: the discriminating ceiling depends on
/// the never-cut reserve, which is a function of the room rather than of this
/// test. The sweep also carries its own vacuity check — at least one budget must
/// have forced a choice between the two risks, or the parity assertion proved
/// nothing.
#[test]
fn direct_and_routed_compose_the_same_room() {
    let room = Room::new("compose");
    let (stale_id, live_id) = seed_two_authors(&room);
    assert_ranking_premise(&room, &stale_id, &live_id);

    let budgets: Vec<usize> = (2..=14).map(|n| n * 250).collect();

    let mut daemon = Daemon::start(&room)
        .unwrap_or_else(|e| panic!("routed composition control requires rallyd: {e}"));
    let routed: Vec<_> = budgets
        .iter()
        .map(|b| risk_composition(&room, *b))
        .collect();
    daemon.stop();
    drop(daemon);

    let direct: Vec<_> = budgets
        .iter()
        .map(|b| risk_composition(&room, *b))
        .collect();

    for (i, budget) in budgets.iter().enumerate() {
        assert_eq!(
            direct[i], routed[i],
            "budget {budget}: direct and routed composed the SAME ledger differently.\n\
             direct  emitted={:?} omitted={:?}\n\
             routed  emitted={:?} omitted={:?}\n\
             stale-peer risk={stale_id} live-peer risk={live_id}",
            direct[i].0, direct[i].1, routed[i].0, routed[i].1,
        );
    }

    // Vacuity check: parity across budgets that all emit everything would be
    // satisfied by any implementation, including the broken one.
    let discriminating = direct
        .iter()
        .any(|(emitted, omitted)| emitted.len() == 1 && omitted.len() == 1);
    assert!(
        discriminating,
        "no budget in the sweep forced a choice between the two risks, so the \
         parity assertion above is vacuous. direct results: {direct:?}"
    );

    // And the choice must be the RELEVANCE one: the stale author's item is the
    // one dropped, even though it is the NEWER of the two. Without
    // `stale_authors` the recency spine alone would keep it and drop the other.
    let (_, omitted) = direct
        .iter()
        .find(|(emitted, omitted)| emitted.len() == 1 && omitted.len() == 1)
        .unwrap();
    assert_eq!(
        omitted[0], stale_id,
        "the stale author's risk should be the one demoted out of the budget; \
         dropping the live author's older item instead means the demotion did \
         not run"
    );
}

/// D6, first consequence — `next` must record a read checkpoint in both modes.
///
/// `maybe_append_read_checkpoint` coalesces when `read_seq <= last_checkpoint`.
/// A routed caller whose `content_max_seq` arrived as 0 therefore wrote NOTHING,
/// every time, and its read position never moved.
#[test]
fn routed_next_advances_the_read_checkpoint() {
    let direct_room = Room::new("ckpt-direct");
    seed_plain(&direct_room);
    let v = direct_room.json(&["next", "--tool", "reader-peer", "--json"]);
    assert_eq!(v["ok"], Value::Bool(true), "direct next: {v}");
    let direct_checkpoints = direct_room.count_kind_by_tool("read", "reader-peer");
    assert!(
        direct_checkpoints >= 1,
        "premise broken: direct `next` did not write a read checkpoint, so the \
         routed comparison below would be meaningless"
    );

    let routed_room = Room::new("ckpt-routed");
    seed_plain(&routed_room);
    let mut daemon = Daemon::start(&routed_room)
        .unwrap_or_else(|e| panic!("routed checkpoint control requires rallyd: {e}"));
    let v = routed_room.json(&["next", "--tool", "reader-peer", "--json"]);
    assert_eq!(v["ok"], Value::Bool(true), "routed next: {v}");
    let routed_checkpoints = routed_room.count_kind_by_tool("read", "reader-peer");
    daemon.stop();

    assert_eq!(
        routed_checkpoints, direct_checkpoints,
        "routed `next` wrote {routed_checkpoints} read checkpoints, direct wrote \
         {direct_checkpoints}. A routed caller that records no checkpoint re-reads \
         the same facts forever."
    );
}

/// D6, second consequence — repeated `next` must not stack duplicate wake
/// intents in routed mode.
///
/// `append_next_wake_intent` dedupes against `snapshot.pending_wakes`. Empty over
/// the wire means the guard never matched, so every poll appended another
/// intent for the same target.
#[test]
fn routed_next_coalesces_wake_intents() {
    fn poll_twice(room: &Room) -> usize {
        // A handoff addressed to the poller is actionable work, which is what
        // makes `next` mint a wake intent at all.
        let v = room.json(&[
            "say",
            "handoff",
            "--tool",
            "peer-one",
            "--to",
            "waker-peer",
            "--subject",
            "please pick this up",
            "--json",
        ]);
        assert_eq!(v["ok"], Value::Bool(true), "handoff: {v}");
        for _ in 0..2 {
            let v = room.json(&["next", "--tool", "waker-peer", "--json"]);
            assert_eq!(v["ok"], Value::Bool(true), "next: {v}");
        }
        room.count_kind_by_tool("wake", "waker-peer")
    }

    let direct_room = Room::new("wake-direct");
    seed_plain(&direct_room);
    let direct_wakes = poll_twice(&direct_room);
    assert_eq!(
        direct_wakes, 1,
        "premise: two direct polls must coalesce to exactly one wake intent"
    );

    let routed_room = Room::new("wake-routed");
    seed_plain(&routed_room);
    let mut daemon = Daemon::start(&routed_room)
        .unwrap_or_else(|e| panic!("routed wake control requires rallyd: {e}"));
    let routed_wakes = poll_twice(&routed_room);
    daemon.stop();

    assert_eq!(
        routed_wakes, direct_wakes,
        "routed polling produced {routed_wakes} wake intents where direct \
         produced {direct_wakes}; the coalescing guard reads `pending_wakes`, \
         which routing was dropping"
    );
    assert_eq!(
        routed_wakes, 1,
        "two routed polls must coalesce to exactly one wake intent"
    );
}

/// A room whose pending wakes exceed the wire bound must still serve routed
/// calls, because each caller only needs its own wakes.
///
/// Before per-caller scoping, every routed snapshot carried the room-wide
/// pending-wake list and failed loud above `MAX_WIRE_PENDING_WAKES` (1,024).
/// Easy Terminal's room held 1,495, so every routed `room`/`next` failed. The
/// seeded wakes here target OTHER tools; the poller's own wake must still
/// coalesce, which proves the scoped list kept the caller's entries.
#[test]
fn routed_calls_survive_more_room_wakes_than_the_wire_bound() {
    const OTHER_WAKES: usize = 1_100;
    let room = Room::new("wake-flood");
    seed_plain(&room);
    let v = room.json(&[
        "say",
        "handoff",
        "--tool",
        "peer-one",
        "--to",
        "waker-peer",
        "--subject",
        "please pick this up",
        "--json",
    ]);
    assert_eq!(v["ok"], Value::Bool(true), "handoff: {v}");
    let v = room.json(&["next", "--tool", "waker-peer", "--json"]);
    assert_eq!(v["ok"], Value::Bool(true), "first next: {v}");
    assert_eq!(
        room.count_kind_by_tool("wake", "waker-peer"),
        1,
        "premise: one wake"
    );

    // Clone the real wake line into many pending wakes for other targets, each
    // with a fresh ledger sequence number after the current maximum.
    let max_seq = room
        .segments()
        .iter()
        .flat_map(|seg| {
            fs::read_to_string(seg)
                .unwrap_or_default()
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter_map(|v| v["seq"].as_i64())
                .collect::<Vec<_>>()
        })
        .max()
        .expect("premise: ledger has lines");
    let mut seeded = 0usize;
    for seg in room.segments() {
        let text = fs::read_to_string(&seg).unwrap();
        let Some(line) = text.lines().find(|l| {
            serde_json::from_str::<Value>(l).is_ok_and(|v| v["payload"]["kind"] == "wake")
        }) else {
            continue;
        };
        let template: Value = serde_json::from_str(line).unwrap();
        let mut extra = String::new();
        for i in 0..OTHER_WAKES {
            let mut v = template.clone();
            let seq = max_seq + 1 + i as i64;
            v["seq"] = Value::from(seq);
            v["payload"]["seq"] = Value::from(seq);
            v["payload"]["event_id"] = Value::String(format!("fact_flood_{i:05}"));
            v["payload"]["target"] = Value::String(format!("other-{i}"));
            v["payload"]["subject"] = Value::String(format!("wake intent for other-{i}: work"));
            extra.push_str(&serde_json::to_string(&v).unwrap());
            extra.push('\n');
        }
        let mut f = fs::OpenOptions::new().append(true).open(&seg).unwrap();
        std::io::Write::write_all(&mut f, extra.as_bytes()).unwrap();
        seeded = OTHER_WAKES;
        break;
    }
    assert_eq!(seeded, OTHER_WAKES, "premise: wake line found and cloned");
    room.reimport_segments();
    let pending_others = room
        .ledger_facts()
        .iter()
        .filter(|f| f["kind"] == "wake" && f["target"] != "waker-peer")
        .count();
    assert!(
        pending_others > 1_024,
        "premise: room wakes exceed the wire bound"
    );

    let mut daemon = Daemon::start(&room)
        .unwrap_or_else(|e| panic!("routed wake-flood control requires rallyd: {e}"));
    let room_v = room.json(&["room", "--json"]);
    let next_v = room.json(&["next", "--tool", "waker-peer", "--json"]);
    let inbox_v = room.json(&["inbox", "--tool", "waker-peer", "--json"]);
    daemon.stop();

    assert_eq!(
        room_v["ok"],
        Value::Bool(true),
        "routed room failed: {room_v}"
    );
    assert_eq!(
        next_v["ok"],
        Value::Bool(true),
        "routed next failed: {next_v}"
    );
    assert_eq!(
        inbox_v["ok"],
        Value::Bool(true),
        "routed inbox failed: {inbox_v}"
    );
    // Cloned wakes keep the template's author, so count by target only.
    let own_wakes = room
        .ledger_facts()
        .iter()
        .filter(|f| f["kind"] == "wake" && f["target"] == "waker-peer")
        .count();
    assert_eq!(
        own_wakes, 1,
        "routed next must still coalesce against the caller's own pending wake"
    );
}

/// Wake expiry must not drop a wake while `next` still offers its item.
///
/// A receipt answers a requires-ack artifact's obligation but does not consume
/// the artifact, so `next` keeps offering `review_artifact` on it. If the wake
/// expired on the receipt, every poll would append a fresh wake. Runs the real
/// `next` in both store modes and counts wakes in the ledger.
#[test]
fn next_does_not_rewake_a_receipt_acked_artifact_every_poll() {
    fn run(room: &Room) -> usize {
        let v = room.json(&[
            "say",
            "artifact",
            "--tool",
            "peer-one",
            "--target",
            "waker-peer",
            "--evidence",
            "requires_ack",
            "--subject",
            "please review this",
            "--json",
        ]);
        assert_eq!(v["ok"], Value::Bool(true), "artifact: {v}");
        let artifact = v["data"]["say"]["fact"]["event_id"]
            .as_str()
            .unwrap_or_else(|| panic!("artifact id: {v}"))
            .to_string();
        let v = room.json(&[
            "say",
            "receipt",
            "--tool",
            "waker-peer",
            "--ref",
            &artifact,
            "--subject",
            "got it",
            "--json",
        ]);
        assert_eq!(v["ok"], Value::Bool(true), "receipt: {v}");
        let mut actions = Vec::new();
        for _ in 0..3 {
            let v = room.json(&["next", "--tool", "waker-peer", "--json"]);
            assert_eq!(v["ok"], Value::Bool(true), "next: {v}");
            actions.push(v["data"]["next"]["action"].clone());
            // Premise: next is offering THIS artifact, so the wake it writes
            // (or coalesces into) points at the receipt-acked artifact.
            assert_eq!(v["data"]["next"]["action"], "review_artifact", "next: {v}");
            assert_eq!(
                v["data"]["next"]["target_event_id"],
                artifact.as_str(),
                "next: {v}"
            );
        }
        let wakes = room
            .ledger_facts()
            .iter()
            .filter(|f| f["kind"] == "wake" && f["target"] == "waker-peer")
            .count();
        assert!(
            wakes >= 1,
            "premise: next offered the artifact and woke ({actions:?})"
        );
        wakes
    }

    let direct_room = Room::new("rewake-direct");
    seed_plain(&direct_room);
    assert_eq!(
        run(&direct_room),
        1,
        "three direct polls must coalesce to one wake"
    );

    let routed_room = Room::new("rewake-routed");
    seed_plain(&routed_room);
    let mut daemon = Daemon::start(&routed_room)
        .unwrap_or_else(|e| panic!("routed rewake control requires rallyd: {e}"));
    let routed = run(&routed_room);
    daemon.stop();
    assert_eq!(routed, 1, "three routed polls must coalesce to one wake");
}

/// `rally locate` answers from a point read (direct: event-id index; routed:
/// the bounded `FactsByEventId` op). Both modes must return the same record
/// for a hit and the same empty answer for a miss.
#[test]
fn locate_is_identical_direct_and_routed_for_hit_and_miss() {
    let room = Room::new("locate-parity");
    let id = room.say_risk("peer-one", "find me later");
    seed_plain(&room);
    let direct_hit = room.json(&["locate", &id, "--json"]);
    let direct_miss = room.json(&["locate", "fact_absent_0000", "--json"]);
    assert_eq!(
        direct_hit["data"]["locate"]["located"]["fact"]["event_id"],
        id.as_str(),
        "premise: direct locate finds the fact: {direct_hit}"
    );
    assert!(
        direct_miss["data"]["locate"]["located"].is_null(),
        "{direct_miss}"
    );

    let mut daemon = Daemon::start(&room)
        .unwrap_or_else(|e| panic!("routed locate control requires rallyd: {e}"));
    let routed_hit = room.json(&["locate", &id, "--json"]);
    let routed_miss = room.json(&["locate", "fact_absent_0000", "--json"]);
    daemon.stop();
    assert_eq!(
        routed_hit, direct_hit,
        "routed locate hit drifted from direct"
    );
    assert_eq!(
        routed_miss, direct_miss,
        "routed locate miss drifted from direct"
    );
}

/// Agents hold shortened ids. A unique prefix resolves; an ambiguous or absent
/// one says so in fields a script can read, in both store modes. The exit
/// contract stays `ok:true`, which the published schema pins.
#[test]
fn locate_resolves_unique_prefixes_and_reports_absent_and_ambiguous() {
    let room = Room::new("locate-prefix");
    let first = room.say_risk("peer-one", "first");
    let second = room.say_risk("peer-one", "second");
    let shared = first
        .bytes()
        .zip(second.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    // Facts one process writes share all but the trailing clock digits.
    let unique = &first[..first.len() - 2];
    let ambiguous = &first[..shared];

    let check = |mode: &str| {
        let exact = room.json(&["locate", &first, "--json"])["data"]["locate"].clone();
        assert_eq!(exact["found"], true, "{mode}: {exact}");
        assert_eq!(exact["ambiguous"], false, "{mode}: {exact}");

        let hit = room.json(&["locate", unique, "--json"])["data"]["locate"].clone();
        assert_eq!(hit["found"], true, "{mode}: {hit}");
        assert_eq!(hit["event_id"], unique, "{mode}: echoes the request");
        assert_eq!(
            hit["located"]["fact"]["event_id"],
            first.as_str(),
            "{mode}: {hit}"
        );

        let many = room.json(&["locate", ambiguous, "--json"]);
        assert_eq!(many["ok"], true, "{mode}: {many}");
        let many = &many["data"]["locate"];
        assert_eq!(many["found"], false, "{mode}: {many}");
        assert_eq!(many["ambiguous"], true, "{mode}: {many}");
        assert!(many["located"].is_null(), "{mode}: never a guess: {many}");
        let candidates = many["candidates"].as_array().unwrap();
        for id in [&first, &second] {
            assert!(
                candidates.contains(&Value::from(id.as_str())),
                "{mode}: {many}"
            );
        }

        let miss = room.json(&["locate", "fact_absent_0000", "--json"]);
        assert_eq!(miss["ok"], true, "{mode}: {miss}");
        let miss = &miss["data"]["locate"];
        assert_eq!(miss["found"], false, "{mode}: {miss}");
        assert_eq!(miss["ambiguous"], false, "{mode}: {miss}");
    };

    check("direct");
    let mut daemon = Daemon::start(&room)
        .unwrap_or_else(|e| panic!("routed locate control requires rallyd: {e}"));
    check("routed");
    daemon.stop();
}

/// Two rooms of one workspace that know each other through the global index,
/// each holding one risk with the given imported id.
fn two_rooms(name: &str, first_id: &str, second_id: &str) -> (Room, Room) {
    let first = Room::new(&format!("{name}-a"));
    let mut second = Room::new(&format!("{name}-b"));
    second.home = first.home.clone();
    for (room, id) in [(&first, first_id), (&second, second_id)] {
        let old = room.say_risk("peer-one", &format!("risk in {}", room.cwd.display()));
        for segment in room.segments() {
            let text = fs::read_to_string(&segment).unwrap();
            fs::write(&segment, text.replace(&old, id)).unwrap();
        }
        room.reimport_segments();
        room.json(&["room", "--json"]);
    }
    (first, second)
}

fn locate_data(room: &Room, id: &str) -> Value {
    let v = room.json(&["locate", id, "--json"]);
    assert_eq!(v["ok"], true, "{v}");
    v["data"]["locate"].clone()
}

/// A room that could not be searched may hold the event that was asked for, so
/// a match elsewhere is not reported as the only one.
#[test]
fn locate_does_not_call_a_match_unique_when_a_room_was_not_searched() {
    let (first, second) = two_rooms("locate-unsearched", "zz_", "zz_bb");
    let ledger = first.ledger_facts();
    first.reimport_segments();

    let partial = locate_data(&second, "zz_");
    assert_eq!(partial["warnings"][0]["code"], "room_missing", "{partial}");
    assert_eq!(partial["found"], false, "{partial}");
    assert_eq!(partial["ambiguous"], true, "{partial}");
    assert!(partial["located"].is_null(), "never a guess: {partial}");
    assert_eq!(partial["candidates"], Value::from(vec!["zz_bb"]));

    // A full id still returns its event, flagged as unconfirmed.
    let exact = locate_data(&second, "zz_bb");
    assert_eq!(exact["found"], true, "{exact}");
    assert_eq!(exact["ambiguous"], true, "{exact}");
    assert_eq!(exact["located"]["fact"]["event_id"], "zz_bb");

    assert_eq!(first.ledger_facts(), ledger, "the ledger was never touched");
    first.json(&["room", "--json"]);
    let rebuilt = locate_data(&second, "zz_");
    assert_eq!(rebuilt["found"], true, "{rebuilt}");
    assert_eq!(rebuilt["ambiguous"], false, "{rebuilt}");
    assert_eq!(rebuilt["located"]["fact"]["event_id"], "zz_");
}

/// Imported ids can collide: two different events are two matches, while a
/// copy of one event in a second room is still one.
#[test]
fn locate_separates_different_events_that_share_an_id() {
    let (first, second) = two_rooms("locate-shared-id", "zz_same", "zz_same");
    for id in ["zz_same", "zz_sa"] {
        let both = locate_data(&second, id);
        assert_eq!(both["found"], false, "{id}: {both}");
        assert_eq!(both["ambiguous"], true, "{id}: {both}");
        assert!(both["located"].is_null(), "{id}: {both}");
        let warnings = both["warnings"].to_string();
        for room in [&first, &second] {
            let name = room.cwd.file_name().unwrap().to_str().unwrap();
            assert!(warnings.contains(name), "{id} names each room: {both}");
        }
    }

    let original = first
        .ledger_facts()
        .into_iter()
        .find(|fact| fact["event_id"] == "zz_same")
        .unwrap();
    for segment in second.segments() {
        let text = fs::read_to_string(&segment).unwrap();
        let lines: Vec<String> = text
            .lines()
            .map(|line| {
                let mut row: Value = serde_json::from_str(line).unwrap();
                if row["payload"]["event_id"] == "zz_same" {
                    let seq = row["payload"]["seq"].clone();
                    row["payload"] = original.clone();
                    row["payload"]["seq"] = seq;
                }
                row.to_string()
            })
            .collect();
        fs::write(&segment, lines.join("\n") + "\n").unwrap();
    }
    second.reimport_segments();
    second.json(&["room", "--json"]);
    for id in ["zz_same", "zz_sa"] {
        let copy = locate_data(&second, id);
        assert_eq!(copy["found"], true, "{id}: {copy}");
        assert_eq!(copy["ambiguous"], false, "{id}: {copy}");
    }
}

/// `rally locate` reply status (bounded `ReplyFacts` read) is identical in
/// both store modes and follows the handoff from pending to done.
#[test]
fn locate_reply_state_is_identical_direct_and_routed() {
    let room = Room::new("reply-parity");
    seed_plain(&room);
    let v = room.json(&[
        "say",
        "handoff",
        "--tool",
        "peer-one",
        "--to",
        "peer-two",
        "--subject",
        "take this",
        "--json",
    ]);
    let handoff = v["data"]["say"]["fact"]["event_id"]
        .as_str()
        .unwrap_or_else(|| panic!("handoff: {v}"))
        .to_string();
    let pending = room.json(&["locate", &handoff, "--json"]);
    assert_eq!(
        pending["data"]["locate"]["reply"]["state"], "pending",
        "{pending}"
    );
    let v = room.json(&[
        "say",
        "resolve",
        "--tool",
        "peer-two",
        "--ref",
        &handoff,
        "--subject",
        "done",
        "--evidence",
        "test receipt",
        "--json",
    ]);
    assert_eq!(v["ok"], Value::Bool(true), "resolve: {v}");
    let direct = room.json(&["locate", &handoff, "--json"]);
    assert_eq!(
        direct["data"]["locate"]["reply"]["state"], "done",
        "{direct}"
    );
    assert_eq!(
        direct["data"]["locate"]["reply"]["by"], "peer-two",
        "{direct}"
    );

    let mut daemon = Daemon::start(&room)
        .unwrap_or_else(|e| panic!("routed reply control requires rallyd: {e}"));
    let routed = room.json(&["locate", &handoff, "--json"]);
    daemon.stop();
    assert_eq!(routed, direct, "routed locate reply drifted from direct");
}

/// `rally recent` filters run in the store (direct) or the daemon (routed,
/// bounded `RecentFacts` op). Both modes must list the same rows, and the
/// default must hide bookkeeping kinds.
#[test]
fn recent_filters_are_identical_direct_and_routed() {
    let room = Room::new("recent-parity");
    seed_plain(&room);
    let v = room.json(&[
        "say",
        "handoff",
        "--tool",
        "peer-one",
        "--to",
        "peer-two",
        "--subject",
        "take this",
        "--json",
    ]);
    assert_eq!(v["ok"], Value::Bool(true), "handoff: {v}");
    let _ = room.json(&["next", "--tool", "peer-two", "--json"]); // writes presence
    let queries: [&[&str]; 5] = [
        &["recent", "--json"],
        &["recent", "--include-bookkeeping", "--json"],
        &["recent", "--kind", "handoff", "--json"],
        &["recent", "--tool", "peer-one", "--since", "1h", "--json"],
        &["recent", "--kind", "risk,handoff", "--limit", "2", "--json"],
    ];
    let rows = |v: &Value| -> Vec<String> {
        v["data"]["recent"]["rows"]
            .as_array()
            .unwrap_or_else(|| panic!("rows: {v}"))
            .iter()
            .map(|r| r["fact"]["event_id"].as_str().unwrap().to_string())
            .collect()
    };
    let kinds = |v: &Value| -> Vec<String> {
        v["data"]["recent"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["fact"]["kind"].as_str().unwrap().to_string())
            .collect()
    };
    let direct = queries.iter().map(|q| room.json(q)).collect::<Vec<_>>();
    assert!(
        kinds(&direct[0]).iter().any(|k| k == "presence"),
        "plain recent --json keeps presence for existing scripts: {:?}",
        kinds(&direct[0])
    );
    assert!(
        kinds(&direct[1]).iter().any(|k| k == "presence"),
        "premise: --include-bookkeeping shows presence"
    );
    assert!(
        !kinds(&direct[3]).iter().any(|k| k == "presence"),
        "a filtered listing hides bookkeeping: {:?}",
        kinds(&direct[3])
    );
    let text = String::from_utf8(room.run(&["recent"]).stdout).unwrap();
    assert!(text.starts_with("recent rows="), "{text}");
    assert!(
        !text.lines().skip(1).any(|l| l.contains(" presence ")),
        "text mode hides bookkeeping: {text}"
    );
    assert_eq!(kinds(&direct[2]), vec!["handoff"]);
    assert_eq!(rows(&direct[4]).len(), 2);

    let mut daemon = Daemon::start(&room)
        .unwrap_or_else(|e| panic!("routed recent control requires rallyd: {e}"));
    let routed = queries.iter().map(|q| room.json(q)).collect::<Vec<_>>();
    daemon.stop();
    for ((q, d), r) in queries.iter().zip(&direct).zip(&routed) {
        assert_eq!(rows(r), rows(d), "routed {q:?} drifted from direct");
    }
}

/// Append managed-session facts (and a presence per tool) to the live
/// segment, cloned from a real ledger line, then rebuild the projection.
/// Launching real sessions needs tmux; the ledger shape is what the
/// session list reads.
fn seed_managed_sessions(room: &Room, tools: &[&str]) {
    let seg = room
        .segments()
        .into_iter()
        .next()
        .expect("premise: a live segment");
    let text = fs::read_to_string(&seg).unwrap();
    let template: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    let mut seq = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v["seq"].as_i64())
        .max()
        .unwrap();
    let mut extra = String::new();
    for (i, tool) in tools.iter().enumerate() {
        for kind in ["session", "presence"] {
            seq += 1;
            let mut v = template.clone();
            v["seq"] = Value::from(seq);
            v["event_type"] = Value::from(kind);
            let p = &mut v["payload"];
            p["seq"] = Value::from(seq);
            p["kind"] = Value::from(kind);
            p["event_id"] = Value::from(format!("fact_seed_{kind}_{i}"));
            p["tool"] = Value::from(*tool);
            p["subject"] = Value::from(format!("{kind} for {tool}"));
            p["ref"] = Value::Null;
            p["target"] = Value::Null;
            p["status"] = Value::from("active");
            p["created_at"] = Value::from(rfc3339_secs_ago(5));
            if kind == "session" {
                p["session"] = serde_json::json!({
                    "session_id": format!("sess-seed-{i}"),
                    "name": format!("seed-{i}"),
                    "agent": "claude",
                    "tool": tool,
                    "backend": "tmux",
                    "cwd": "/tmp",
                    "target": format!("seed:{i}"),
                    "daemon_registered": false,
                });
            }
            extra.push_str(&serde_json::to_string(&v).unwrap());
            extra.push('\n');
        }
    }
    let mut f = fs::OpenOptions::new().append(true).open(&seg).unwrap();
    std::io::Write::write_all(&mut f, extra.as_bytes()).unwrap();
    room.reimport_segments();
}

/// D0 narrow reads: `backlog list` (FactsOfKinds) and `sessions`
/// (SessionViewFacts) must answer the same direct and through the daemon.
#[test]
fn backlog_and_sessions_are_identical_direct_and_routed() {
    let room = Room::new("narrow-reads");
    seed_plain(&room);
    for (id, intent) in [("task-1", "first"), ("task-2", "second")] {
        let v = room.json(&[
            "backlog",
            "add",
            "--json",
            "--tool",
            "peer-one",
            "--id",
            id,
            "--intent",
            intent,
            "--owns",
            "src/lib.rs",
        ]);
        assert_eq!(v["ok"], Value::Bool(true), "backlog add: {v}");
    }
    seed_managed_sessions(&room, &["agent-a:1", "agent-b:1"]);
    let direct_backlog = room.json(&["backlog", "list", "--json"]);
    let direct_sessions = room.json(&["sessions", "--json"]);
    let session_count = |v: &Value| {
        v["data"]["sessions"]["sessions"]
            .as_array()
            .or_else(|| v["data"]["sessions"].as_array())
            .map(Vec::len)
    };
    assert_eq!(
        session_count(&direct_sessions),
        Some(2),
        "premise: two managed sessions listed: {direct_sessions}"
    );
    assert_eq!(
        direct_backlog["data"]["backlog"]["items"]
            .as_array()
            .map(Vec::len),
        Some(2),
        "premise: two backlog items: {direct_backlog}"
    );
    let mut daemon = Daemon::start(&room)
        .unwrap_or_else(|e| panic!("routed narrow-read control requires rallyd: {e}"));
    let routed_backlog = room.json(&["backlog", "list", "--json"]);
    let routed_sessions = room.json(&["sessions", "--json"]);
    daemon.stop();
    assert_eq!(
        routed_backlog, direct_backlog,
        "routed backlog list drifted"
    );
    assert_eq!(routed_sessions, direct_sessions, "routed sessions drifted");
}

/// `status --global` consumes `last_activity_ts`; both store modes must report
/// the timestamp of the ledger's highest-seq fact rather than a default null.
#[test]
fn direct_and_routed_status_report_last_activity() {
    let room = Room::new("last-activity");
    seed_plain(&room);
    let expected = latest_fact_timestamp(&room);

    let direct = status_last_activity(&room);
    assert_eq!(direct, expected, "direct status used the wrong room age");

    let mut daemon = Daemon::start(&room)
        .unwrap_or_else(|e| panic!("routed status control requires rallyd: {e}"));
    let routed = status_last_activity(&room);
    daemon.stop();
    assert_eq!(routed, expected, "routed status dropped last_activity_ts");
}

/// The wire side-channel must never become part of the public room response.
#[test]
fn wire_internals_are_absent_from_public_room_json() {
    let room = Room::new("public-json");
    seed_plain(&room);

    let direct = room.json(&["room", "--json"]);
    assert_no_wire_internals(&direct, "direct room JSON");

    let mut daemon = Daemon::start(&room)
        .unwrap_or_else(|e| panic!("routed public-JSON control requires rallyd: {e}"));
    let routed = room.json(&["room", "--json"]);
    daemon.stop();
    assert_no_wire_internals(&routed, "routed room JSON");
}

/// The ADJACENT move — a FIFTH skipped field, added later, silently dropped
/// again.
///
/// The three tests above prove the four fields that exist today survive routing.
/// None of them would notice a new `#[serde(skip)]` field, and that is exactly
/// how this defect class arrived: a serialization annotation chosen for the
/// public schema quietly decided a wire question too. So the invariant is
/// asserted structurally over the source rather than behaviourally over one
/// snapshot.
///
/// Reading the source is deliberate. The alternative — enumerating skipped
/// fields at runtime — cannot work: a skipped field is by definition absent from
/// the serialized form, so there is nothing to reflect over.
///
#[test]
fn every_skipped_snapshot_field_rides_the_wire_side_channel() {
    let store_rs = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("store.rs");
    let src = fs::read_to_string(&store_rs).expect("read store.rs");

    let body = |decl: &str| -> String {
        let start = src
            .find(decl)
            .unwrap_or_else(|| panic!("{decl} not found in store.rs"));
        let rest = &src[start..];
        let end = rest
            .find("\n}\n")
            .unwrap_or_else(|| panic!("unterminated {decl}"));
        rest[..end].to_string()
    };

    let snapshot_body = body("struct RoomSnapshot {");
    let internals_body = body("struct SnapshotInternals {");
    let impl_body = body("impl RoomSnapshot {");

    let mut skipped: Vec<String> = Vec::new();
    let mut pending = false;
    for line in snapshot_body.lines() {
        let trimmed = line.trim();
        if trimmed == "#[serde(skip)]" {
            pending = true;
            continue;
        }
        if pending && let Some(rest) = trimmed.strip_prefix("pub(crate) ") {
            let name = rest.split(':').next().unwrap_or("").trim();
            skipped.push(name.to_string());
            pending = false;
        }
    }

    assert!(
        !skipped.is_empty(),
        "premise: RoomSnapshot should still have skipped fields; if it genuinely \
         has none, delete this test rather than letting it pass vacuously"
    );

    for field in &skipped {
        // This local index is consumed before paging; the exact scalar is on the wire.
        // store::paging_regression_revalidate_total_precedes_the_later_done_map_bound
        // proves its 1,400-item total survives a bounded wire round trip without the index.
        if field == "open_queue_full_later_done" {
            assert!(snapshot_body.contains("clients read the exact scalar instead"));
            assert!(src.contains("pub(crate) open_queue_revalidate_total: Option<usize>"));
            continue;
        }
        assert!(
            internals_body.contains(&format!("pub(crate) {field}:")),
            "RoomSnapshot.{field} is #[serde(skip)] but is not carried by \
             SnapshotInternals, so it arrives empty in routed mode. Either add it \
             to SnapshotInternals (and to internals()/restore_internals()), or \
             state in its doc comment why an empty value over the daemon wire is \
             correct."
        );
        assert!(
            impl_body.contains(&format!("{field}: self.{field}")),
            "RoomSnapshot.{field} is not lifted into SnapshotInternals"
        );
        assert!(
            impl_body.contains(&format!("self.{field} = internals.{field}")),
            "SnapshotInternals.{field} is not restored into RoomSnapshot"
        );
    }
}
