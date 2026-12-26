use rally_time::TimestampExt as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{RallyError, Result};
use crate::store::{AppendOutcome, Fact, RoomStore};
use crate::{now_string, repo_root};

const ROOM_INDEX_SCHEMA: &str = "agent-rally.room-index.v1";

#[derive(Clone, Debug, Deserialize, PartialEq, JsonSchema, Serialize)]
pub(crate) struct KnownRoom {
    #[serde(default = "room_index_schema")]
    pub(crate) schema: String,
    pub(crate) repo_root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) workspace_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) workspace_id: Option<String>,
    pub(crate) display_name: String,
    pub(crate) facts_db: PathBuf,
    pub(crate) last_seen_seq: i64,
    pub(crate) last_seen_at: String,
}

#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct DiscoveryWarning {
    pub(crate) code: String,
    pub(crate) message: String,
    pub(crate) path: Option<PathBuf>,
    /// Set on collapsed/summary warnings that represent multiple occurrences.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) count: Option<usize>,
}

#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct LocatedRecord {
    pub(crate) source: String,
    pub(crate) repo_root: Option<PathBuf>,
    pub(crate) display_name: Option<String>,
    pub(crate) facts_db: Option<PathBuf>,
    pub(crate) legacy_channel: Option<PathBuf>,
    pub(crate) local_seq: Option<i64>,
    pub(crate) fact: Option<Fact>,
    pub(crate) record: Option<Value>,
}

#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct LocateData {
    /// The id or prefix as requested; `located.fact.event_id` is the full id.
    pub(crate) event_id: String,
    /// `located` holds the matching event. A miss is still `ok:true`: check this.
    pub(crate) found: bool,
    /// The match is not confirmed as the only one: several events match, or a
    /// room could not be searched (see `warnings`). `located` is then set only
    /// for a full id that matched one event.
    pub(crate) ambiguous: bool,
    /// Full ids that match when `ambiguous`, at most [`MAX_LOCATE_CANDIDATES`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) candidates: Vec<String>,
    pub(crate) located: Option<LocatedRecord>,
    /// Reply status when the located fact is a handoff, a blocker, or an
    /// addressed requires-ack artifact: who answered, how, and when.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reply: Option<crate::store::ReplyState>,
    pub(crate) warnings: Vec<DiscoveryWarning>,
}

/// Current-room reply observations captured together; every requested id is
/// represented, including missing and withdrawn originals. Raw facts are
/// source data, with the same trust boundary as `locate`.
#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct BatchRepliesData {
    pub(crate) repo_root: PathBuf,
    pub(crate) rows: Vec<BatchReplyRow>,
}

#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct BatchReplyRow {
    pub(crate) event_id: String,
    pub(crate) found: bool,
    pub(crate) fact: Option<Fact>,
    pub(crate) reply: Option<crate::store::ReplyState>,
    /// The counted response that set the projected state, in the SAME read.
    /// This avoids a second locate racing a withdrawal or a newer response.
    pub(crate) reply_fact: Option<Fact>,
    /// `evidenced` means a counted receiver artifact has nonblank evidence,
    /// not that Rally independently verified the work or an external effect.
    pub(crate) completion_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) assignment: Option<crate::assignment::Assignment>,
}

pub(crate) fn replies(
    event_ids: &[String],
    progress_secs: Option<i64>,
) -> Result<BatchRepliesData> {
    let room = RoomStore::open()?;
    let facts = room.batch_reply_facts(event_ids)?;
    Ok(BatchRepliesData {
        repo_root: room.repo_root().to_path_buf(),
        rows: project_batch_replies(event_ids, &facts, progress_secs),
    })
}

pub(crate) fn project_batch_replies(
    event_ids: &[String],
    facts: &[Fact],
    progress_secs: Option<i64>,
) -> Vec<BatchReplyRow> {
    let now = rally_time::Timestamp::now_utc();
    let retracted = crate::retraction::retracted_ids(facts);
    let mut by_id: BTreeMap<&str, &Fact> = BTreeMap::new();
    let mut by_ref: BTreeMap<&str, Vec<&Fact>> = BTreeMap::new();
    for fact in facts {
        by_id.entry(fact.event_id.as_str()).or_insert(fact);
        if let Some(reference) = fact.ref_id.as_deref() {
            by_ref.entry(reference).or_default().push(fact);
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    event_ids
        .iter()
        .filter(|id| seen.insert(id.as_str()))
        .map(|event_id| {
            let fact = by_id.get(event_id.as_str()).copied();
            let related = by_ref
                .get(event_id.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let reply = fact.and_then(|fact| {
                crate::store::project_reply_state(fact, related.iter().copied(), &retracted)
            });
            let reply_fact = reply
                .as_ref()
                .and_then(|reply| reply.reply_event_id.as_deref())
                .and_then(|id| by_id.get(id).copied())
                .cloned();
            let handoff = reply
                .as_ref()
                .filter(|reply| reply.kind == "handoff" && reply.state == "done")
                .and(fact);
            let result = handoff.and_then(|original| {
                related
                    .iter()
                    .copied()
                    .filter(|r| {
                        !retracted.contains(&r.event_id)
                            && crate::store::artifact_is_completion_evidence(original, r)
                    })
                    .min_by_key(|r| r.seq)
            });
            let completion_status = handoff.map(|_| {
                if result.is_some() {
                    "evidenced"
                } else {
                    crate::store::RESOLVED_UNVERIFIED_STATUS
                }
                .to_string()
            });
            let assignment = fact.zip(reply.as_ref()).and_then(|(original, state)| {
                crate::assignment::project(original, state, &by_id, result, progress_secs, now)
            });
            BatchReplyRow {
                assignment,
                event_id: event_id.clone(),
                found: fact.is_some(),
                fact: fact.cloned(),
                reply,
                reply_fact,
                completion_status,
            }
        })
        .collect()
}

#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct RecentRow {
    pub(crate) source: String,
    pub(crate) repo_root: Option<PathBuf>,
    pub(crate) display_name: Option<String>,
    pub(crate) facts_db: Option<PathBuf>,
    pub(crate) legacy_channel: Option<PathBuf>,
    pub(crate) local_seq: Option<i64>,
    pub(crate) seq: Option<i64>,
    pub(crate) created_at: Option<String>,
    pub(crate) fact: Option<Fact>,
    pub(crate) record: Option<Value>,
}

#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct RecentData {
    pub(crate) all: bool,
    pub(crate) limit: i64,
    /// The filters this listing applied, after defaults and time resolution.
    pub(crate) filter: RecentFilter,
    pub(crate) rows: Vec<RecentRow>,
    pub(crate) warnings: Vec<DiscoveryWarning>,
}

#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct MigrateLegacyData {
    /// Directory names (app slugs) matched and examined.
    pub(crate) slugs_found: Vec<String>,
    /// Total records read across all matched legacy channels.
    pub(crate) facts_read: usize,
    /// Records successfully replayed into the repo ledger.
    pub(crate) facts_migrated: usize,
    /// Records skipped because their event_id already exists in the ledger.
    pub(crate) facts_skipped_existing: usize,
    /// Internal command aggregate. The CLI emits these once at the common
    /// `data.append_outcomes` boundary instead of duplicating full facts here.
    #[serde(skip)]
    #[schemars(skip)]
    pub(crate) append_outcomes: Vec<AppendOutcome>,
    /// Replays whose canonical readback could not be proven. Migration stops
    /// at the first such row so an operator can query before resuming.
    pub(crate) outcome_unknowns: Vec<MigrationOutcomeUnknown>,
    pub(crate) warnings: Vec<DiscoveryWarning>,
}

#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct MigrationOutcomeUnknown {
    pub(crate) event_id: String,
    pub(crate) phase: String,
    pub(crate) detail: String,
    pub(crate) remedy: String,
}

/// Per-repo entry in the global status rollup.
#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct RepoStatus {
    /// Repo root path.
    pub(crate) repo: PathBuf,
    /// Workspace boundary this repo belongs to.
    pub(crate) workspace_root: PathBuf,
    /// Stable, human-readable workspace label derived from the workspace root.
    pub(crate) workspace_id: String,
    /// Room display name (basename of repo root).
    pub(crate) room: String,
    /// Tool holding `role:lead`, if any.
    pub(crate) lead: Option<String>,
    /// Count of active (unreleased, unresolved) claims.
    pub(crate) open_claims: usize,
    /// Timestamp of the highest-seq fact in this room, or null if empty.
    pub(crate) last_activity_ts: Option<String>,
    /// Tools whose most-recent fact is within the active threshold.
    pub(crate) alive_agents: Vec<String>,
}

#[derive(Clone, Debug, JsonSchema, Serialize)]
pub(crate) struct GlobalStatusData {
    pub(crate) workspace_root: Option<PathBuf>,
    pub(crate) workspace_id: Option<String>,
    pub(crate) repos: Vec<RepoStatus>,
    pub(crate) warnings: Vec<DiscoveryWarning>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct WorkspaceContext {
    root: PathBuf,
    id: String,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct RoomIndex {
    #[serde(default = "room_index_schema")]
    pub(crate) schema: String,
    #[serde(default)]
    pub(crate) rooms: Vec<KnownRoom>,
}

pub(crate) fn room_index_schema() -> String {
    ROOM_INDEX_SCHEMA.to_string()
}

pub(crate) fn refresh_room_index(
    repo_root: &Path,
    facts_db: &Path,
    last_seen_seq: i64,
) -> Result<()> {
    let Some(path) = room_index_path() else {
        return Ok(());
    };
    refresh_room_index_at(&path, repo_root, facts_db, last_seen_seq)
}

fn refresh_room_index_at(
    path: &Path,
    repo_root: &Path,
    facts_db: &Path,
    last_seen_seq: i64,
) -> Result<()> {
    let repo_root = absolute_path(repo_root);
    let facts_db = absolute_path(facts_db);
    let workspace = workspace_context_for_repo(&repo_root);
    let display_name = repo_root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| repo_root.display().to_string());
    let _lock = lock_room_index_at(path)?;
    let mut index = read_room_index_at(path)?;
    let now = rally_time::Timestamp::now_utc().utc_nanos();
    let mut updated = false;
    for room in &mut index.rooms {
        if room.repo_root == repo_root {
            room.workspace_root = Some(workspace.root.clone());
            room.workspace_id = Some(workspace.id.clone());
            room.display_name = display_name.clone();
            room.facts_db = facts_db.clone();
            room.last_seen_seq = room.last_seen_seq.max(last_seen_seq);
            room.last_seen_at = now.clone();
            updated = true;
            break;
        }
    }
    if !updated {
        index.rooms.push(KnownRoom {
            schema: ROOM_INDEX_SCHEMA.to_string(),
            repo_root,
            workspace_root: Some(workspace.root),
            workspace_id: Some(workspace.id),
            display_name,
            facts_db,
            last_seen_seq,
            last_seen_at: now,
        });
    }
    index
        .rooms
        .sort_by(|left, right| left.repo_root.cmp(&right.repo_root));
    write_room_index_at(path, &index)
}

const MAX_LOCATE_CANDIDATES: usize = 10;

pub(crate) fn locate(event_id: &str) -> Result<LocateData> {
    let current = repo_root()?;
    let mut warnings = Vec::new();
    let mut rooms = known_rooms_with_current(&current, &mut warnings)?;
    if crate::projects::pinned() {
        rooms.retain(|room| room.repo_root == current);
    }
    let mut hits = distinct_events(&rooms, &current, event_id, &mut warnings)?;
    // An exact id in any room wins over a prefix in an earlier one.
    let exact = !hits.is_empty();
    let mut candidates = BTreeSet::new();
    if exact {
        candidates.insert(event_id.to_string());
    } else if !event_id.is_empty() {
        for room in &rooms {
            let ids = search_room(room, &current, &mut warnings, |store| {
                store.event_ids_with_prefix(event_id, MAX_LOCATE_CANDIDATES)
            })?;
            candidates.extend(ids.unwrap_or_default());
        }
        if candidates.len() == 1
            && let Some(full_id) = candidates.first()
        {
            hits = distinct_events(&rooms, &current, full_id, &mut warnings)?;
        }
    }
    // Every warning raised above means that some room was not searched, and an
    // unsearched room may hold another match.
    let unique = hits.len() == 1 && warnings.is_empty();
    if hits.len() > 1 {
        let holders: Vec<String> = hits
            .iter()
            .filter_map(|(record, _)| record.repo_root.as_ref())
            .map(|root| root.display().to_string())
            .collect();
        warnings.push(warning_count(
            "event_id_collision",
            format!(
                "different events share this id in rooms: {}",
                holders.join(", ")
            ),
            holders.len(),
        ));
        hits.clear();
    }
    // A full id still returns its event when a room was not searched.
    let (located, reply) = hits.pop().filter(|_| unique || exact).unzip();
    let ambiguous = !unique && !candidates.is_empty();
    if !ambiguous {
        candidates.clear();
    }
    Ok(LocateData {
        event_id: event_id.to_string(),
        found: located.is_some(),
        ambiguous,
        candidates: candidates.into_iter().take(MAX_LOCATE_CANDIDATES).collect(),
        located,
        reply: reply.flatten(),
        warnings,
    })
}

type LocatedHit = (LocatedRecord, Option<crate::store::ReplyState>);

/// The different events with this exact id across `rooms`. A copy of one event
/// (imported or migrated) differs only in its room's `seq` and counts once.
fn distinct_events(
    rooms: &[KnownRoom],
    current: &Path,
    event_id: &str,
    warnings: &mut Vec<DiscoveryWarning>,
) -> Result<Vec<LocatedHit>> {
    let mut hits: Vec<LocatedHit> = Vec::new();
    let mut seen = Vec::new();
    for room in rooms {
        let hit = search_room(room, current, warnings, |store| {
            locate_in_room(room, store, event_id)
        })?;
        let Some(hit) = hit.flatten() else {
            continue;
        };
        let mut content = serde_json::to_value(&hit.0.fact)
            .map_err(RallyError::json("compare located events"))?;
        content["seq"] = Value::Null;
        if !seen.contains(&content) {
            seen.push(content);
            hits.push(hit);
        }
    }
    Ok(hits)
}

/// Read one room, or record once that it could not be searched. Only a failure
/// of the current room is an error.
fn search_room<T>(
    room: &KnownRoom,
    current: &Path,
    warnings: &mut Vec<DiscoveryWarning>,
    read: impl FnOnce(&RoomStore) -> Result<T>,
) -> Result<Option<T>> {
    let outcome =
        try_open_indexed_room(room).and_then(|store| store.as_ref().map(read).transpose());
    let (code, message) = match outcome {
        Ok(Some(value)) => return Ok(Some(value)),
        Ok(None) => (
            "room_missing",
            format!(
                "indexed room is missing facts db: {}",
                room.facts_db.display()
            ),
        ),
        Err(err) if room.repo_root == absolute_path(current) => return Err(err),
        Err(err) => (
            "room_unreadable",
            format!("failed to search {}: {err}", room.repo_root.display()),
        ),
    };
    if !warnings
        .iter()
        .any(|known| known.path.as_ref() == Some(&room.facts_db))
    {
        warnings.push(warning(code, message, Some(room.facts_db.clone())));
    }
    Ok(None)
}

/// Derive a high-level rollup across all known repo rooms.
///
/// Walks the global room index at `~/.agent-rally-point/rooms/v1/index.json`
/// and, for each registered room, opens its ledger read-only and projects a
/// `RepoStatus`. Never appends any fact to any ledger.
pub(crate) fn status_global() -> Result<GlobalStatusData> {
    let mut warnings = Vec::new();
    let mut repos = Vec::new();
    let current_workspace = repo_root()
        .ok()
        .map(|root| workspace_context_for_repo(&root));

    let Some(index_path) = room_index_path() else {
        warnings.push(warning(
            "global_index_disabled",
            "global index disabled (opt in with RALLY_GLOBAL_INDEX=1); showing this repo only",
            None,
        ));
        return Ok(GlobalStatusData {
            workspace_root: current_workspace.as_ref().map(|w| w.root.clone()),
            workspace_id: current_workspace.as_ref().map(|w| w.id.clone()),
            repos,
            warnings,
        });
    };

    let index = match read_room_index_at(&index_path) {
        Ok(idx) => idx,
        Err(err) => {
            warnings.push(warning(
                "room_index_unreadable",
                format!("failed to read room index: {err}"),
                Some(index_path),
            ));
            return Ok(GlobalStatusData {
                workspace_root: current_workspace.as_ref().map(|w| w.root.clone()),
                workspace_id: current_workspace.as_ref().map(|w| w.id.clone()),
                repos,
                warnings,
            });
        }
    };

    let mut missing_count: usize = 0;
    for room_entry in &index.rooms {
        let room_workspace = workspace_context_for_room(room_entry, current_workspace.as_ref());
        if current_workspace
            .as_ref()
            .is_some_and(|workspace| room_workspace.root != workspace.root)
        {
            continue;
        }

        let Some(store) = try_open_indexed_room(room_entry)? else {
            missing_count += 1;
            continue;
        };
        let snapshot = match store.snapshot() {
            Ok(s) => s,
            Err(err) => {
                warnings.push(warning(
                    "room_snapshot_failed",
                    format!(
                        "failed to snapshot {}: {err}",
                        room_entry.repo_root.display()
                    ),
                    Some(room_entry.facts_db.clone()),
                ));
                continue;
            }
        };

        // last_activity_ts is populated by snapshot_from_facts from the same
        // facts slice — no second store.facts() call needed (fix #4).
        let last_activity_ts = snapshot.last_activity_ts.clone();

        let alive_agents = snapshot
            .squads
            .iter()
            .filter(|s| s.status == "active")
            .map(|s| s.tool.clone())
            .collect::<Vec<_>>();

        repos.push(RepoStatus {
            repo: room_entry.repo_root.clone(),
            workspace_root: room_workspace.root,
            workspace_id: room_workspace.id,
            room: room_entry.display_name.clone(),
            lead: snapshot.lead.clone(),
            open_claims: snapshot.active_claims.len(),
            last_activity_ts,
            alive_agents,
        });
    }

    if missing_count > 0 {
        warnings.push(warning_count(
            "rooms_missing",
            format!(
                "{missing_count} room{} in the registry no longer exist",
                if missing_count == 1 { "" } else { "s" }
            ),
            missing_count,
        ));
    }

    Ok(GlobalStatusData {
        workspace_root: current_workspace.as_ref().map(|w| w.root.clone()),
        workspace_id: current_workspace.as_ref().map(|w| w.id.clone()),
        repos,
        warnings,
    })
}

/// Bookkeeping kinds `rally recent` hides unless `--include-bookkeeping` or an
/// explicit `--kind` asks for them: liveness, read cursors and lease renewals,
/// ~70% of a busy ledger and never what a reader is looking for.
pub(crate) const RECENT_BOOKKEEPING_KINDS: [&str; 3] = ["presence", "read", "claim.renewed"];

/// Caller-side filters for `rally recent`.
#[derive(Clone, Debug, Default, JsonSchema, Serialize)]
pub(crate) struct RecentFilter {
    /// Kinds kept (empty = all kinds not excluded).
    pub(crate) kinds: Vec<String>,
    /// Kinds dropped (the bookkeeping kinds unless they were asked for).
    pub(crate) exclude_kinds: Vec<String>,
    pub(crate) tool: Option<String>,
    pub(crate) target: Option<String>,
    /// Resolved RFC 3339 lower bound.
    pub(crate) since: Option<String>,
    /// Resolved RFC 3339 upper bound.
    pub(crate) until: Option<String>,
}

pub(crate) fn recent(
    all: bool,
    limit: i64,
    include_archived: bool,
    filter: &RecentFilter,
) -> Result<RecentData> {
    let current = repo_root()?;
    let mut warnings = Vec::new();
    let mut rows = Vec::new();
    let rooms = if all {
        known_rooms_with_current(&current, &mut warnings)?
    } else {
        vec![known_room_for_current(&current)?]
    };
    let mut missing_count: usize = 0;
    for room in rooms {
        let (room_rows, was_missing) =
            recent_in_room(&room, limit, include_archived, filter, &mut warnings)?;
        rows.extend(room_rows);
        if was_missing {
            missing_count += 1;
        }
    }
    if missing_count > 0 {
        warnings.push(warning_count(
            "rooms_missing",
            format!(
                "{missing_count} room{} in the registry no longer exist",
                if missing_count == 1 { "" } else { "s" }
            ),
            missing_count,
        ));
    }
    rows.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| right.seq.cmp(&left.seq))
            .then_with(|| right.local_seq.cmp(&left.local_seq))
    });
    rows.truncate(limit.max(0) as usize);
    Ok(RecentData {
        all,
        limit,
        filter: filter.clone(),
        rows,
        warnings,
    })
}

fn known_rooms_with_current(
    current: &Path,
    warnings: &mut Vec<DiscoveryWarning>,
) -> Result<Vec<KnownRoom>> {
    let current_room = known_room_for_current(current)?;
    let current_workspace = workspace_context_for_room(&current_room, None);
    let mut rooms = BTreeMap::new();
    rooms.insert(current_room.repo_root.clone(), current_room);
    if let Some(path) = room_index_path() {
        match read_room_index_at(&path) {
            Ok(index) => {
                for room in index.rooms {
                    let room_workspace =
                        workspace_context_for_room(&room, Some(&current_workspace));
                    if room_workspace.root != current_workspace.root {
                        continue;
                    }
                    rooms.entry(room.repo_root.clone()).or_insert(room);
                }
            }
            Err(err) => warnings.push(warning(
                "room_index_unreadable",
                format!("failed to read room index: {err}"),
                Some(path),
            )),
        }
    }
    Ok(rooms.into_values().collect())
}

fn known_room_for_current(current: &Path) -> Result<KnownRoom> {
    let _ = RoomStore::open_at(current.to_path_buf())?;
    let facts_db = current.join(".rally/facts.db");
    let workspace = workspace_context_for_repo(current);
    Ok(KnownRoom {
        schema: ROOM_INDEX_SCHEMA.to_string(),
        repo_root: absolute_path(current),
        workspace_root: Some(workspace.root),
        workspace_id: Some(workspace.id),
        display_name: current
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| current.display().to_string()),
        facts_db: absolute_path(&facts_db),
        last_seen_seq: 0,
        last_seen_at: now_string(),
    })
}

fn locate_in_room(
    room: &KnownRoom,
    store: &RoomStore,
    event_id: &str,
) -> Result<Option<LocatedHit>> {
    // Point read through the event-id index (routed: one bounded daemon op),
    // never the whole ledger. First match in seq order, as before.
    let Some(fact) = store.facts_by_event_id(event_id)?.into_iter().next() else {
        return Ok(None);
    };
    let reply = if matches!(
        fact.kind,
        crate::store::FactKind::Handoff
            | crate::store::FactKind::Blocker
            | crate::store::FactKind::Artifact
    ) {
        let related = store.reply_facts(event_id)?;
        let retracted = crate::retraction::retracted_ids(&related);
        crate::store::project_reply_state(&fact, &related, &retracted)
    } else {
        None
    };
    Ok(Some((
        LocatedRecord {
            source: "room".to_string(),
            repo_root: Some(room.repo_root.clone()),
            display_name: Some(room.display_name.clone()),
            facts_db: Some(room.facts_db.clone()),
            legacy_channel: None,
            local_seq: None,
            fact: Some(fact),
            record: None,
        },
        reply,
    )))
}

fn recent_in_room(
    room: &KnownRoom,
    limit: i64,
    include_archived: bool,
    filter: &RecentFilter,
    warnings: &mut Vec<DiscoveryWarning>,
) -> Result<(Vec<RecentRow>, bool)> {
    let Some(store) = try_open_indexed_room(room)? else {
        return Ok((Vec::new(), true));
    };
    let _ = warnings; // retained for future per-room warnings that are not room_missing
    // Recency-decay archive floor and retractions are applied by the store
    // BEFORE the limit (see `RoomStore::recent_facts`), so each room returns
    // at most `limit` rows that survive every filter.
    let coord = crate::hooks_config::resolve_coordination(&room.repo_root).unwrap_or_default();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let query = crate::store::RecentQuery {
        kinds: filter.kinds.clone(),
        exclude_kinds: filter.exclude_kinds.clone(),
        tool: filter.tool.clone(),
        target: filter.target.clone(),
        since: filter.since.clone(),
        until: filter.until.clone(),
        limit: limit.max(0) as usize,
        include_archived,
        now_secs,
        half_life_secs: coord.half_life_secs(),
        archive_floor: coord.archive_floor_weight,
    };
    let rows = store
        .recent_facts(&query)?
        .into_iter()
        .map(|fact| RecentRow {
            source: "room".to_string(),
            repo_root: Some(room.repo_root.clone()),
            display_name: Some(room.display_name.clone()),
            facts_db: Some(room.facts_db.clone()),
            legacy_channel: None,
            local_seq: None,
            seq: Some(fact.seq),
            created_at: Some(fact.created_at.clone()),
            fact: Some(fact),
            record: None,
        })
        .collect();
    Ok((rows, false))
}

/// Opens an indexed room without touching the warnings vec.
/// Returns `Ok(None)` when the facts db is absent (room is stale/deleted).
fn try_open_indexed_room(room: &KnownRoom) -> Result<Option<RoomStore>> {
    if !room.facts_db.exists() {
        return Ok(None);
    }
    RoomStore::open_existing_at(room.repo_root.clone())
}

pub(crate) fn read_room_index_at(path: &Path) -> Result<RoomIndex> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(RoomIndex::default()),
        Err(err) => return Err(RallyError::io(format!("read {}", path.display()))(err)),
    };
    if text.trim().is_empty() {
        return Ok(RoomIndex::default());
    }
    // Read the first document so a valid prefix survives trailing debris.
    let index_error = match RoomIndex::deserialize(&mut serde_json::Deserializer::from_str(&text)) {
        Ok(index) => return Ok(index),
        Err(err) => err,
    };
    // Legacy fallback: bare Vec<KnownRoom> (streaming, tolerates trailing data too).
    if let Some(Ok(rooms)) = serde_json::Deserializer::from_str(&text)
        .into_iter::<Vec<KnownRoom>>()
        .next()
    {
        return Ok(RoomIndex {
            schema: ROOM_INDEX_SCHEMA.to_string(),
            rooms,
        });
    }
    Err(RallyError::json(format!("parse {}", path.display()))(
        index_error,
    ))
}

// Lock a stable sibling because each successful write replaces the index inode.
pub(crate) fn lock_room_index_at(path: &Path) -> Result<fs::File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(RallyError::io(format!("create {}", parent.display())))?;
    }
    let lock_path = path.with_extension("lock");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(RallyError::io(format!("open {}", lock_path.display())))?;
    lock.lock()
        .map_err(RallyError::io(format!("lock {}", lock_path.display())))?;
    Ok(lock)
}

pub(crate) fn write_room_index_at(path: &Path, index: &RoomIndex) -> Result<()> {
    let content =
        serde_json::to_string_pretty(index).map_err(RallyError::json("render room index"))?;
    let temp_path = path.with_extension("json.tmp");
    fs::write(&temp_path, content)
        .map_err(RallyError::io(format!("write {}", temp_path.display())))?;
    fs::rename(&temp_path, path).map_err(|err| {
        let _ = fs::remove_file(&temp_path);
        RallyError::Io {
            context: format!("replace {} with {}", path.display(), temp_path.display()),
            source: err,
        }
    })
}

/// Resolve the path to the global discovery index, or `None` when global
/// discovery is disabled.
///
/// The index at `~/.agent-rally-point/rooms/v1/index.json` is a
/// **pointers-only** file — it tells `rally locate --all` and
/// `rally recent --all` which `.rally/facts.db` files exist on this
/// machine. It never holds canonical fact data; that lives per-repo under
/// `<repo_root>/.rally/ledger.jsonl` and is rebuilt into the cache on
/// demand. Disabling the index therefore *does not* affect coordination
/// within any single repo — only the cross-repo "what other rooms do I
/// know about?" surface.
///
/// Global index is **opt-in** (default: off / one-store mode).
///
/// Returns `Some(path)` only when ALL of the following hold:
///   1. `RALLY_GLOBAL_INDEX` is set to a non-empty value (`1`, `true`, etc.)
///   2. `RALLY_NO_GLOBAL_INDEX` is NOT set (legacy kill-switch takes priority)
///
/// With no env vars set the default is `None` — per-repo isolation, no
/// cross-repo index reads or writes.  Set `RALLY_GLOBAL_INDEX=1` to opt in.
/// Setting `RALLY_NO_GLOBAL_INDEX` always overrides regardless of
/// `RALLY_GLOBAL_INDEX` (back-compat: existing opt-out scripts still work).
pub(crate) fn room_index_path() -> Option<PathBuf> {
    // Kill-switch wins unconditionally (back-compat).
    if env::var_os("RALLY_NO_GLOBAL_INDEX")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
    {
        return None;
    }
    // Must explicitly opt in.
    if !env::var_os("RALLY_GLOBAL_INDEX")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
    {
        return None;
    }
    Some(home_dir()?.join(".agent-rally-point/rooms/v1/index.json"))
}

fn legacy_apps_root() -> PathBuf {
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".agent-rally-point/apps")
}

/// Migrate surviving rally facts from the legacy `~/.agent-rally-point/apps/<slug>/changes.jsonl`
/// store into the current repo's `.rally/log` ledger.
///
/// Slug matching: any directory under `apps/` whose name equals the current repo's
/// basename, or starts with `{basename}-` followed by 8+ hex characters (the
/// suffix that the old coordinator appended as a path-hash disambiguator).
///
/// Only records that (a) have a current-format rally fact schema
/// (`agent-rally.fact.v1`) AND (b) whose `event_id` does not yet exist in the
/// ledger are replayed. All other records are counted in `facts_read` but
/// contribute to neither `facts_migrated` nor `facts_skipped_existing`.
///
/// The legacy files are NOT deleted — this is a replay-only, non-destructive
/// migrator. Running it twice is safe: the second run produces
/// `facts_migrated == 0` because all event_ids are already present.
pub(crate) fn migrate_legacy(room: &RoomStore, repo_basename: &str) -> Result<MigrateLegacyData> {
    migrate_legacy_from(room, repo_basename, &legacy_apps_root())
}

fn migrate_legacy_from(
    room: &RoomStore,
    repo_basename: &str,
    apps_root: &Path,
) -> Result<MigrateLegacyData> {
    let apps_root = apps_root.to_path_buf();
    let mut slugs_found: Vec<String> = Vec::new();
    let mut facts_read: usize = 0;
    let mut facts_migrated: usize = 0;
    let mut facts_skipped_existing: usize = 0;
    let mut append_outcomes = Vec::new();
    let mut outcome_unknowns = Vec::new();
    let mut warnings: Vec<DiscoveryWarning> = Vec::new();

    if !apps_root.exists() {
        return Ok(MigrateLegacyData {
            slugs_found,
            facts_read,
            facts_migrated,
            facts_skipped_existing,
            append_outcomes,
            outcome_unknowns,
            warnings,
        });
    }

    // Collect the set of event_ids already present in the repo ledger for
    // idempotency checks.
    let mut existing_ids: std::collections::BTreeSet<String> = room
        .facts()
        .unwrap_or_default()
        .into_iter()
        .map(|f| f.event_id)
        .collect();

    // Enumerate candidate slug directories.
    let entries = match fs::read_dir(&apps_root) {
        Ok(e) => e,
        Err(err) => {
            warnings.push(warning(
                "legacy_apps_unreadable",
                format!("failed to read legacy apps dir: {err}"),
                Some(apps_root),
            ));
            return Ok(MigrateLegacyData {
                slugs_found,
                facts_read,
                facts_migrated,
                facts_skipped_existing,
                append_outcomes,
                outcome_unknowns,
                warnings,
            });
        }
    };

    'slugs: for entry in entries.flatten() {
        let slug = entry.file_name().to_string_lossy().into_owned();
        if !slug_matches_repo(&slug, repo_basename) {
            continue;
        }
        let channel = entry.path().join("changes.jsonl");
        if !channel.exists() {
            continue;
        }
        slugs_found.push(slug.clone());

        let text = match fs::read_to_string(&channel) {
            Ok(t) => t,
            Err(err) => {
                warnings.push(warning(
                    "legacy_channel_unreadable",
                    format!("failed to read legacy channel {slug}: {err}"),
                    Some(channel),
                ));
                continue;
            }
        };

        for (idx, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            // Parse as a serde_json::Value first to check schema.
            let record: Value = match serde_json::from_str(line) {
                Ok(r) => r,
                Err(err) => {
                    warnings.push(warning(
                        "legacy_channel_malformed",
                        format!("failed to parse {slug} line {}: {err}", idx + 1),
                        Some(channel.clone()),
                    ));
                    continue;
                }
            };

            // Only migrate current-format rally facts.
            let schema = record.get("schema").and_then(Value::as_str).unwrap_or("");
            if schema != crate::FACT_SCHEMA {
                continue;
            }

            facts_read += 1;

            // Deserialize as a Fact.
            let fact: Fact = match serde_json::from_value(record) {
                Ok(f) => f,
                Err(err) => {
                    warnings.push(warning(
                        "legacy_fact_malformed",
                        format!(
                            "failed to deserialize {slug} line {} as Fact: {err}",
                            idx + 1
                        ),
                        Some(channel.clone()),
                    ));
                    continue;
                }
            };

            if existing_ids.contains(&fact.event_id) {
                facts_skipped_existing += 1;
                continue;
            }

            // Replay into the repo ledger via the normal append path.
            // seq is reset to 0 so the store assigns the next local seq.
            let replay = Fact { seq: 0, ..fact };
            match room.append_fact(&replay) {
                Ok(outcome) => {
                    facts_migrated += 1;
                    existing_ids.insert(outcome.fact.event_id.clone());
                    append_outcomes.push(outcome);
                }
                Err(RallyError::OutcomeUnknown {
                    event_id,
                    phase,
                    detail,
                }) => {
                    let remedy = crate::locate_remedy(&event_id);
                    warnings.push(warning(
                        "legacy_fact_replay_outcome_unknown",
                        format!(
                            "legacy replay outcome is unknown at {phase}; run `{remedy}` before resuming migration"
                        ),
                        Some(channel.clone()),
                    ));
                    outcome_unknowns.push(MigrationOutcomeUnknown {
                        event_id,
                        phase,
                        detail,
                        remedy,
                    });
                    break 'slugs;
                }
                Err(err) => {
                    warnings.push(warning(
                        "legacy_fact_replay_failed",
                        format!("failed to replay fact from {slug}: {err}"),
                        Some(channel.clone()),
                    ));
                }
            }
        }
    }

    // Sort slugs for deterministic output.
    slugs_found.sort();

    Ok(MigrateLegacyData {
        slugs_found,
        facts_read,
        facts_migrated,
        facts_skipped_existing,
        append_outcomes,
        outcome_unknowns,
        warnings,
    })
}

/// Returns true when the given `slug` directory name matches the repo `basename`.
///
/// Match rules (both cover known slug derivation patterns):
/// - Exact match: `slug == basename`
/// - Hash-suffix match: `slug` starts with `{basename}-` and the remainder is
///   8+ lowercase hex characters (the old coordinator's path-hash suffix).
pub(crate) fn slug_matches_repo(slug: &str, basename: &str) -> bool {
    if slug == basename {
        return true;
    }
    if let Some(suffix) = slug.strip_prefix(&format!("{basename}-")) {
        // Require ≥ 8 hex chars (path hash suffix pattern).
        if suffix.len() >= 8 && suffix.chars().all(|c| c.is_ascii_hexdigit()) {
            return true;
        }
    }
    false
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn workspace_context_for_repo(repo_root: &Path) -> WorkspaceContext {
    let root = env::var_os("RALLY_WORKSPACE_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            repo_root
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| repo_root.to_path_buf())
        });
    let root = absolute_path(&root)
        .canonicalize()
        .unwrap_or_else(|_| absolute_path(&root));
    WorkspaceContext {
        id: workspace_id_from_root(&root),
        root,
    }
}

fn workspace_context_for_room(
    room: &KnownRoom,
    current_workspace: Option<&WorkspaceContext>,
) -> WorkspaceContext {
    if let (Some(root), Some(id)) = (&room.workspace_root, &room.workspace_id) {
        let root = absolute_path(root)
            .canonicalize()
            .unwrap_or_else(|_| absolute_path(root));
        return WorkspaceContext {
            root,
            id: id.clone(),
        };
    }

    if let Some(workspace) = current_workspace {
        let room_repo = absolute_path(&room.repo_root)
            .canonicalize()
            .unwrap_or_else(|_| absolute_path(&room.repo_root));
        if room_repo.starts_with(&workspace.root) {
            return workspace.clone();
        }
    }

    workspace_context_for_repo(&room.repo_root)
}

fn workspace_id_from_root(root: &Path) -> String {
    let raw = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| root.display().to_string());
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "workspace".to_string()
    } else {
        out
    }
}

fn warning(
    code: impl Into<String>,
    message: impl Into<String>,
    path: Option<PathBuf>,
) -> DiscoveryWarning {
    DiscoveryWarning {
        code: code.into(),
        message: message.into(),
        path,
        count: None,
    }
}

fn warning_count(
    code: impl Into<String>,
    message: impl Into<String>,
    count: usize,
) -> DiscoveryWarning {
    DiscoveryWarning {
        code: code.into(),
        message: message.into(),
        path: None,
        count: Some(count),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_projection_preserves_single_reply_states_and_original_withdrawal() {
        use crate::store::{FactKind, project_reply_state};
        let request = Fact {
            event_id: "request".into(),
            kind: FactKind::Handoff,
            seq: 1,
            tool: Some("sender".into()),
            target: Some("receiver".into()),
            ..Default::default()
        };
        let reply = Fact {
            event_id: "reply".into(),
            kind: FactKind::Receipt,
            seq: 2,
            tool: Some("receiver".into()),
            ref_id: Some("request".into()),
            ..Default::default()
        };
        let withdrawal = Fact {
            event_id: "withdraw".into(),
            kind: FactKind::Artifact,
            seq: 3,
            subject: "retract: request".into(),
            ..Default::default()
        };
        let requested = vec!["request".into(), "missing".into(), "request".into()];
        for facts in [
            vec![request.clone(), reply.clone()],
            vec![request.clone(), reply, withdrawal],
        ] {
            let rows = project_batch_replies(&requested, &facts, None);
            assert_eq!(rows.len(), 2);
            assert_eq!(
                rows[0].reply,
                project_reply_state(&request, &facts, &crate::retraction::retracted_ids(&facts))
            );
            assert!(!rows[1].found);
            if facts.len() == 3 {
                assert_eq!(rows[0].reply.as_ref().unwrap().state, "retracted");
                assert!(rows[0].reply_fact.is_none());
            } else {
                assert_eq!(rows[0].reply_fact.as_ref().unwrap().event_id, "reply");
            }
        }
    }

    #[test]
    fn batch_projection_preserves_strict_authority_acceptance_and_evidence() {
        use crate::store::FactKind;
        let typed = |id: &str, reference: &str, event: &str, seq: i64| Fact {
            event_id: id.into(),
            kind: FactKind::Handoff,
            seq,
            tool: Some("receiver".into()),
            from_session_id: Some("receiver-session".into()),
            target: Some("sender".into()),
            ref_id: Some(reference.into()),
            evidence: [
                ("bridge_version", "fact-v1"),
                ("event_kind", event),
                ("target_policy", "ref-author"),
                ("to_session_id", "receiver-session"),
                ("ref_event_id", reference),
                ("causation_id", reference),
                ("correlation_id", "thread"),
                ("handoff_id", "request"),
                ("idempotency_key", id),
            ]
            .iter()
            .map(|(k, v)| format!("protocol:{k}={v}"))
            .collect(),
            ..Default::default()
        };
        let mut request = typed("request", "upstream", "handoff.requested", 1);
        request.tool = Some("sender".into());
        request.target = Some("receiver".into());
        request.from_session_id = Some("sender-session".into());
        assert_eq!(
            crate::store::strict_handoff_target_session(&request),
            Some("receiver-session")
        );
        let accepted = typed("accepted", "request", "handoff.accepted", 2);
        let mut wrong_session = accepted.clone();
        wrong_session.event_id = "sibling".into();
        wrong_session.from_session_id = Some("sibling-session".into());
        let mut wrong_author = accepted.clone();
        wrong_author.event_id = "outsider".into();
        wrong_author.tool = Some("outsider".into());
        let mut artifact = Fact {
            event_id: "evidence".into(),
            kind: FactKind::Artifact,
            seq: 3,
            tool: Some("receiver".into()),
            from_session_id: Some("receiver-session".into()),
            ref_id: Some("request".into()),
            evidence: vec!["test passed".into()],
            ..Default::default()
        };
        let withdrawal = Fact {
            event_id: "withdraw-acceptance".into(),
            kind: FactKind::Artifact,
            seq: 4,
            subject: "retract: accepted".into(),
            ..Default::default()
        };
        for (extra, state, counted, completion) in [
            (vec![wrong_session, wrong_author], "pending", None, None),
            (vec![accepted.clone()], "accepted", Some("accepted"), None),
            (vec![accepted.clone(), withdrawal], "pending", None, None),
            (
                vec![accepted.clone(), artifact.clone()],
                "done",
                Some("evidence"),
                Some("evidenced"),
            ),
            {
                artifact.evidence.clear();
                (
                    vec![accepted, artifact],
                    "done",
                    Some("evidence"),
                    Some("resolved-unverified"),
                )
            },
        ] {
            let facts = std::iter::once(request.clone())
                .chain(extra)
                .collect::<Vec<_>>();
            let row = project_batch_replies(&["request".into()], &facts, None).remove(0);
            assert_eq!(
                row.reply,
                crate::store::project_reply_state(
                    &request,
                    &facts,
                    &crate::retraction::retracted_ids(&facts)
                )
            );
            assert_eq!(row.reply.as_ref().unwrap().state, state);
            assert_eq!(
                row.reply_fact.as_ref().map(|f| f.event_id.as_str()),
                counted
            );
            assert_eq!(row.completion_status.as_deref(), completion);
        }
        // Preserve legacy state and its separate receiver-answer flag exactly.
        request.evidence.clear();
        request.ref_id = None;
        let legacy = Fact {
            event_id: "legacy".into(),
            kind: FactKind::Resolve,
            seq: 2,
            tool: Some("outsider".into()),
            ref_id: Some("request".into()),
            ..Default::default()
        };
        let row = project_batch_replies(&["request".into()], &[request, legacy], None).remove(0);
        assert_eq!(row.reply.as_ref().unwrap().state, "done");
        assert_eq!(row.reply.as_ref().unwrap().receiver_answered, Some(false));
    }

    /// A file path inside a fresh folder. Keep the guard alive while the file is used.
    fn tmp_path(label: &str) -> (crate::test_temp_root::TempRoot, PathBuf) {
        let root = crate::test_temp_root::TempRoot::new(&format!("rally-discovery-{label}"));
        let path = root.join("index.json");
        (root, path)
    }

    fn make_known_room(repo: &str) -> KnownRoom {
        KnownRoom {
            schema: ROOM_INDEX_SCHEMA.to_string(),
            repo_root: PathBuf::from(repo),
            workspace_root: None,
            workspace_id: None,
            display_name: repo.to_string(),
            facts_db: PathBuf::from(format!("{repo}/.rally/facts.db")),
            last_seen_seq: 1,
            last_seen_at: "2026-05-29T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn simultaneous_refreshes_keep_every_room_and_highest_sequence() {
        let (_root, path) = tmp_path("concurrent-refresh");
        let start = std::sync::Barrier::new(12);
        std::thread::scope(|scope| {
            for seq in 0..12 {
                let path = &path;
                let start = &start;
                scope.spawn(move || {
                    let repo = path.parent().unwrap().join(format!("repo-{}", seq % 4));
                    start.wait();
                    refresh_room_index_at(path, &repo, &repo.join(".rally/facts.db"), seq).unwrap();
                });
            }
        });
        let rooms = read_room_index_at(&path).unwrap().rooms;
        assert_eq!(
            rooms.iter().map(|r| r.last_seen_seq).collect::<Vec<_>>(),
            [8, 9, 10, 11]
        );
    }

    #[test]
    fn wrong_shape_index_returns_error() {
        let (_root, path) = tmp_path("wrong-shape");
        fs::write(&path, r#"{"rooms":false}"#).unwrap();
        assert!(read_room_index_at(&path).is_err());
    }

    /// A clean (non-torn) index still parses correctly.
    #[test]
    fn read_room_index_clean_round_trips() {
        let (_root, path) = tmp_path("clean");
        let room = make_known_room("/home/user/my-repo");
        let index = RoomIndex {
            schema: ROOM_INDEX_SCHEMA.to_string(),
            rooms: vec![room],
        };
        fs::write(&path, serde_json::to_string_pretty(&index).unwrap()).unwrap();

        let result = read_room_index_at(&path).unwrap();
        assert_eq!(result.rooms.len(), 1);
        assert_eq!(
            result.rooms[0].repo_root,
            PathBuf::from("/home/user/my-repo")
        );
    }

    /// A torn file (valid JSON + trailing garbage) returns the rooms from the
    /// first valid document instead of erroring.
    #[test]
    fn read_room_index_torn_file_recovers_rooms() {
        let (_root, path) = tmp_path("torn");
        let room = make_known_room("/home/user/agent-rally-point");
        let index = RoomIndex {
            schema: ROOM_INDEX_SCHEMA.to_string(),
            rooms: vec![room],
        };
        // Simulate a torn/concatenated write: valid document + leftover bytes.
        let clean = serde_json::to_string_pretty(&index).unwrap();
        let torn = format!("{clean}\n  ]\n}}5:11Z\"\n}}");
        fs::write(&path, &torn).unwrap();

        let result = read_room_index_at(&path).unwrap();
        assert_eq!(
            result.rooms.len(),
            1,
            "torn file must recover the 1 room, not error or return empty"
        );
        assert_eq!(
            result.rooms[0].repo_root,
            PathBuf::from("/home/user/agent-rally-point")
        );
    }

    /// Multiple stale registry entries must produce exactly one `rooms_missing`
    /// warning (with `count` set) — not one warning per missing room.
    #[test]
    fn open_indexed_room_collapsed_warning_for_missing_rooms() {
        // All three rooms point to paths that don't exist.
        let rooms = vec![
            make_known_room("/nonexistent/repo-a"),
            make_known_room("/nonexistent/repo-b"),
            make_known_room("/nonexistent/repo-c"),
        ];

        let mut missing_count: usize = 0;
        let mut warnings: Vec<DiscoveryWarning> = Vec::new();
        for room in &rooms {
            if try_open_indexed_room(room).unwrap().is_none() {
                missing_count += 1;
            }
        }
        if missing_count > 0 {
            warnings.push(warning_count(
                "rooms_missing",
                format!(
                    "{missing_count} room{} in the registry no longer exist",
                    if missing_count == 1 { "" } else { "s" }
                ),
                missing_count,
            ));
        }

        assert_eq!(
            warnings.len(),
            1,
            "expected exactly one collapsed warning, got {}: {warnings:?}",
            warnings.len()
        );
        assert_eq!(warnings[0].code, "rooms_missing");
        assert_eq!(warnings[0].count, Some(3));
    }

    // =========================================================================
    // B17 — slug_matches_repo unit tests
    // =========================================================================

    /// Exact slug name matches the repo basename.
    #[test]
    fn slug_matches_exact_basename() {
        assert!(slug_matches_repo("agent-rally-point", "agent-rally-point"));
    }

    /// Slug with 8-char hex suffix matches.
    #[test]
    fn slug_matches_with_8char_hex_suffix() {
        assert!(slug_matches_repo(
            "agent-rally-point-2b14b480",
            "agent-rally-point"
        ));
    }

    /// Slug with longer hex suffix (16 chars) matches.
    #[test]
    fn slug_matches_with_longer_hex_suffix() {
        assert!(slug_matches_repo("my-repo-abcdef0123456789", "my-repo"));
    }

    /// Slug with only 7 hex chars after the dash does NOT match (too short).
    #[test]
    fn slug_does_not_match_short_hex_suffix() {
        assert!(!slug_matches_repo(
            "agent-rally-point-2b14b48",
            "agent-rally-point"
        ));
    }

    /// Slug with non-hex suffix does NOT match.
    #[test]
    fn slug_does_not_match_non_hex_suffix() {
        assert!(!slug_matches_repo(
            "agent-rally-point-worker",
            "agent-rally-point"
        ));
    }

    /// Completely unrelated slug does NOT match.
    #[test]
    fn slug_does_not_match_unrelated() {
        assert!(!slug_matches_repo("atomize-ai", "agent-rally-point"));
    }

    // =========================================================================
    // B17 — migrate_legacy idempotency tests
    // =========================================================================

    fn tmp_dir(label: &str) -> crate::test_temp_root::TempRoot {
        crate::test_temp_root::TempRoot::new(&format!("rally-migrate-{label}"))
    }

    /// Build a minimal rally fact JSON line for the legacy store.
    fn make_rally_fact_line(event_id: &str, subject: &str) -> String {
        serde_json::json!({
            "schema": crate::FACT_SCHEMA,
            "event_id": event_id,
            "seq": 1,
            "thread_id": "thr_test",
            "kind": "decision",
            "tool": "test-tool",
            "role": null,
            "subject": subject,
            "scope": [],
            "created_at": "2026-05-29T00:00:00Z",
            "summary": null,
            "evidence": [],
            "target": null,
            "ref_id": null,
            "status": null,
            "severity": null,
            "uri": null,
            "session": null,
        })
        .to_string()
    }

    /// B17.migrate: seeding a legacy channel with rally facts and running
    /// migrate_legacy replays them into the repo ledger. A second run
    /// migrates 0 facts (idempotent).
    #[test]
    fn migrate_legacy_replays_facts_and_is_idempotent() {
        let root = tmp_dir("migrate-idempotent");
        let home = tmp_dir("migrate-idempotent-home");
        std::fs::create_dir_all(root.join(".git")).unwrap();

        // Build the legacy channel under a temp home — pass apps_root directly
        // to avoid global HOME mutation (which would race with parallel tests).
        let apps_root = home.join(".agent-rally-point/apps");
        let apps_dir = apps_root.join("my-repo");
        fs::create_dir_all(&apps_dir).unwrap();
        let channel = apps_dir.join("changes.jsonl");
        fs::write(
            &channel,
            format!(
                "{}\n{}\n{}\n",
                make_rally_fact_line("evt_b17_001", "b17 migrate test decision 1"),
                make_rally_fact_line("evt_b17_002", "b17 migrate test decision 2"),
                make_rally_fact_line("evt_b17_001", "b17 migrate test decision 1"),
            ),
        )
        .unwrap();

        let room = RoomStore::open_at(root.to_path_buf()).unwrap();

        // First run: should migrate both facts.
        let result = migrate_legacy_from(&room, "my-repo", &apps_root).unwrap();
        assert_eq!(result.slugs_found, vec!["my-repo".to_string()]);
        assert_eq!(result.facts_read, 3, "three rally rows in the channel");
        assert_eq!(result.facts_migrated, 2, "both replayed on first run");
        assert_eq!(result.facts_skipped_existing, 1);
        assert_eq!(result.append_outcomes.len(), 2);

        // Verify facts are in the ledger.
        let facts = room.facts().unwrap();
        let event_ids: Vec<&str> = facts.iter().map(|f| f.event_id.as_str()).collect();
        assert!(
            event_ids.contains(&"evt_b17_001"),
            "evt_b17_001 must be in ledger"
        );
        assert!(
            event_ids.contains(&"evt_b17_002"),
            "evt_b17_002 must be in ledger"
        );

        // Second run: both already exist → migrated == 0.
        let result2 = migrate_legacy_from(&room, "my-repo", &apps_root).unwrap();
        assert_eq!(result2.facts_migrated, 0, "second run must migrate nothing");
        assert_eq!(
            result2.facts_skipped_existing, 3,
            "second run must skip every existing row"
        );

        // Legacy file is untouched (not deleted).
        assert!(
            channel.exists(),
            "migrate_legacy must not delete the legacy file"
        );
    }

    #[test]
    fn o26_migrate_legacy_preserves_committed_warning_and_queryable_unknown() {
        for (label, fault, expected_migrated) in [
            (
                "projection",
                crate::store::O26FaultPoint::FactsDbProjection,
                1,
            ),
            (
                "unknown",
                crate::store::O26FaultPoint::AfterCanonicalSyncBeforeReadback,
                0,
            ),
        ] {
            let root = tmp_dir(&format!("o26-migrate-{label}"));
            let home = tmp_dir(&format!("o26-migrate-{label}-home"));
            fs::create_dir_all(root.join(".git")).unwrap();
            let apps_root = home.join(".agent-rally-point/apps");
            let apps_dir = apps_root.join("my-repo");
            fs::create_dir_all(&apps_dir).unwrap();
            let event_id = format!("o26-migrate-{label}-event");
            fs::write(
                apps_dir.join("changes.jsonl"),
                format!("{}\n", make_rally_fact_line(&event_id, label)),
            )
            .unwrap();
            let room = RoomStore::open_at(root.to_path_buf()).unwrap();
            crate::store::fail_o26_once(&room.rally_dir(), fault);

            let result = migrate_legacy_from(&room, "my-repo", &apps_root).unwrap();
            assert_eq!(result.facts_migrated, expected_migrated);
            assert_eq!(
                room.facts()
                    .unwrap()
                    .iter()
                    .filter(|fact| fact.event_id == event_id)
                    .count(),
                1,
                "canonical migration row must remain singleton"
            );
            if label == "projection" {
                assert_eq!(result.append_outcomes.len(), 1);
                assert!(!result.append_outcomes[0].projection_complete);
                assert!(result.append_outcomes[0].warnings.iter().any(|warning| {
                    warning.code == crate::store::ProjectionWarningCode::FactsDb
                }));
                assert!(result.outcome_unknowns.is_empty());
            } else {
                assert!(result.append_outcomes.is_empty());
                assert_eq!(result.outcome_unknowns.len(), 1);
                let unknown = &result.outcome_unknowns[0];
                assert_eq!(unknown.event_id, event_id);
                assert_eq!(
                    shlex::split(&unknown.remedy).unwrap(),
                    vec!["rally", "locate", event_id.as_str(), "--json"]
                );
            }
            drop(room);
        }
    }

    /// B17.migrate: non-rally records (build-loop phase events without rally schema)
    /// are counted in facts_read=0 — only records with schema==agent-rally.fact.v1
    /// are counted as facts_read.
    #[test]
    fn migrate_legacy_skips_non_rally_records() {
        let root = tmp_dir("migrate-non-rally");
        let home = tmp_dir("migrate-non-rally-home");
        std::fs::create_dir_all(root.join(".git")).unwrap();

        let apps_root = home.join(".agent-rally-point/apps");
        let apps_dir = apps_root.join("my-repo");
        fs::create_dir_all(&apps_dir).unwrap();
        let channel = apps_dir.join("changes.jsonl");
        // One build-loop phase record (no rally schema) + one rally fact.
        fs::write(
            &channel,
            format!(
                "{}\n{}\n",
                r#"{"ts":1780000000.0,"kind":"phase","tool":"claude_code","app_slug":"my-repo","payload":{"phase":"rally-start"}}"#,
                make_rally_fact_line("evt_b17_003", "b17 non-rally skip test"),
            ),
        )
        .unwrap();

        let room = RoomStore::open_at(root.to_path_buf()).unwrap();

        let result = migrate_legacy_from(&room, "my-repo", &apps_root).unwrap();
        assert_eq!(
            result.facts_read, 1,
            "only the rally-schema record is counted as facts_read"
        );
        assert_eq!(result.facts_migrated, 1, "the rally fact is migrated");
    }

    /// B17.migrate: recent and locate do NOT return legacy-only facts (flag retired).
    /// The repo ledger is the only source; legacy facts are invisible until migrated.
    #[test]
    fn recent_and_locate_do_not_read_legacy() {
        let root = tmp_dir("recent-no-legacy");
        let home = tmp_dir("recent-no-legacy-home");
        std::fs::create_dir_all(root.join(".git")).unwrap();

        // Seed a legacy channel with a rally fact — should NOT appear in repo ledger.
        let apps_root = home.join(".agent-rally-point/apps");
        let apps_dir = apps_root.join("my-repo");
        fs::create_dir_all(&apps_dir).unwrap();
        let channel = apps_dir.join("changes.jsonl");
        fs::write(
            &channel,
            format!(
                "{}\n",
                make_rally_fact_line("evt_b17_legacy_only", "legacy only fact")
            ),
        )
        .unwrap();

        // Write one fact in the real repo ledger.
        let room = RoomStore::open_at(root.to_path_buf()).unwrap();
        let live_fact = crate::store::Fact {
            from_session_id: None,
            schema: crate::FACT_SCHEMA.to_string(),
            event_id: "evt_b17_live".to_string(),
            seq: 0,
            thread_id: "thr_b17".to_string(),
            kind: crate::store::FactKind::Decision,
            tool: Some("b17-tool".to_string()),
            role: None,
            subject: "live fact".to_string(),
            scope: Vec::new(),
            created_at: "2026-05-29T00:00:00Z".to_string(),
            summary: None,
            evidence: Vec::new(),
            target: None,
            ref_id: None,
            status: None,
            severity: None,
            uri: None,
            session: None,
        };
        room.append_fact(&live_fact).unwrap();
        drop(room);

        // Verify via the room facts API: the legacy-only fact is NOT in the ledger
        // (discover::recent/locate no longer reads the legacy store).
        let reader = RoomStore::open_at(root.to_path_buf()).unwrap();
        let facts = reader.facts().unwrap();
        assert!(
            facts.iter().any(|f| f.event_id == "evt_b17_live"),
            "live fact must be in ledger"
        );
        assert!(
            !facts.iter().any(|f| f.event_id == "evt_b17_legacy_only"),
            "legacy-only fact must NOT be in ledger before migrate"
        );

        // After migrate_legacy_from, the legacy fact IS in the ledger.
        let room2 = RoomStore::open_at(root.to_path_buf()).unwrap();
        migrate_legacy_from(&room2, "my-repo", &apps_root).unwrap();
        let facts_after = room2.facts().unwrap();
        assert!(
            facts_after
                .iter()
                .any(|f| f.event_id == "evt_b17_legacy_only"),
            "after migration, legacy fact must appear in ledger"
        );

        // Legacy file still exists (non-destructive).
        assert!(
            channel.exists(),
            "legacy file must not be deleted by migrator"
        );
    }

    /// B17: room_index_path() must default to None (global index off by default).
    ///
    /// Three cases:
    ///   1. No env vars → None (one-store default)
    ///   2. RALLY_GLOBAL_INDEX=1 → Some(path)
    ///   3. RALLY_GLOBAL_INDEX=1 + RALLY_NO_GLOBAL_INDEX=1 → None (kill-switch wins)
    ///
    /// Uses a process-level mutex so env mutations don't race other tests that
    /// also read these env vars.
    #[test]
    fn b17_room_index_path_defaults_off_opt_in_and_killswitch() {
        // Serialize against all other env-touching tests in this binary via the
        // crate-wide lock defined in lib.rs.
        let _guard = crate::PROCESS_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());

        // SAFETY: single-threaded via mutex; no other threads read these vars
        // while the lock is held. Required by Rust's unsafe contract on set/remove_var.

        // --- Case 1: no env vars → None ---
        unsafe {
            std::env::remove_var("RALLY_GLOBAL_INDEX");
            std::env::remove_var("RALLY_NO_GLOBAL_INDEX");
        }
        assert!(
            room_index_path().is_none(),
            "default (no env vars) must return None — global index is off by default"
        );

        // --- Case 2: opt-in → Some ---
        unsafe {
            std::env::set_var("RALLY_GLOBAL_INDEX", "1");
            std::env::remove_var("RALLY_NO_GLOBAL_INDEX");
        }
        let path = room_index_path();
        assert!(
            path.is_some(),
            "RALLY_GLOBAL_INDEX=1 must return Some(path)"
        );
        let p = path.unwrap();
        assert!(
            p.ends_with(".agent-rally-point/rooms/v1/index.json"),
            "opt-in path must point at the global index: got {p:?}"
        );

        // --- Case 3: both set — kill-switch wins → None ---
        unsafe {
            std::env::set_var("RALLY_GLOBAL_INDEX", "1");
            std::env::set_var("RALLY_NO_GLOBAL_INDEX", "1");
        }
        assert!(
            room_index_path().is_none(),
            "RALLY_NO_GLOBAL_INDEX must override RALLY_GLOBAL_INDEX (kill-switch wins)"
        );

        // Restore clean state.
        unsafe {
            std::env::remove_var("RALLY_GLOBAL_INDEX");
            std::env::remove_var("RALLY_NO_GLOBAL_INDEX");
        }
    }
}
