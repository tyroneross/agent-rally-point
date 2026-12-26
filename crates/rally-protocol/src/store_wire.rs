// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Typed wire contract for the per-repo `rallyd` store daemon (BACKLOG S-P3,
//! ADR-02). This is the FROZEN coupling surface between the routed store client
//! (`rally-cli::store_client`, Chunk C) and the daemon dispatcher
//! (`rally-cli::rallyd_core`, Chunk B). Both build against the types here; any
//! change is a stop-the-line Chunk-A amendment, never patched unilaterally.
//!
//! ## Framing (mirrors `daemon_client.rs::round_trip`, L3)
//!
//! Line-delimited JSON: the client writes one [`StoreRequest`] serialised to a
//! single line (`\n`-terminated) and reads one [`StoreResponse`] line back.
//! One request → one reply over a dedicated connection, so no `id` correlation
//! field is needed (the ptyd `{"id","method","params"}` envelope is the framing
//! *inspiration*; here the whole typed [`StoreRequest`] IS the line).
//!
//! ## Why the payloads are `serde_json::Value` (KEY CONTRACT DECISION)
//!
//! The store payload types — `Fact`, `RoomSnapshot`, `ReadReceipt`,
//! `ActiveClaimRecord` — live in `rally-cli` as `pub(crate)` types, and
//! `rally-cli` *depends on* `rally-protocol`. Referencing them here would be a
//! circular crate dependency. ADR-02 froze the wire home in `rally-protocol`
//! (the zero-extra-dep serde crate), so the resolution is: the ENVELOPE
//! ([`StoreRequest`]/[`StoreResponse`] and the closed [`StoreOp`]/[`StoreOk`]
//! enums) is fully typed and closed here; the leaf payloads travel as
//! [`serde_json::Value`] and are strictly (de)serialised into the concrete
//! `pub(crate)` types AT the `rally-cli` boundary (`Fact` etc. all derive
//! `Serialize + Deserialize`, verified against the segment-replay and
//! snapshot-cache paths). Closed-enum validation therefore holds at both the
//! envelope (unknown `kind` → deserialise error) and the leaf (concrete
//! `Deserialize`) layers. Zero new deps: only `serde` + `serde_json`, already
//! `rally-protocol`'s charter.
//!
//! ## Engagement scoping (L9 / R4)
//!
//! Every store op carries the CLIENT's already-resolved [`StoreRequest::engagement`]
//! label. The single-threaded daemon dispatcher applies it per request via
//! `DirectRoomStore::set_engagement_scope` before dispatching, and NEVER
//! consults its own process env. `None` = resolve the room default
//! (active-engagement file → UTC date), no env read.
//!
//! ## Transport-error mapping (R7 / G8) — documented contract, enforced in rally-cli
//!
//! Wire *store* errors ([`StoreError`]) map onto the existing `RallyError`
//! variants with exit-code parity (`kind` selects the variant; `code` is the
//! redundant exit code). TRANSPORT-layer failures — connect/read timeout,
//! connection reset, an over-long line (> [`MAX_LINE_BYTES`]), or a
//! `repo_root` mismatch — have NO direct-path equivalent and map to
//! `RallyError::Command` (exit 1) with a daemon-status/stop remedy. An
//! incompatible `wire_version` instead maps to typed `IncompatibleWire` and
//! fails before routing or direct fallback. These classes are therefore
//! excluded from the fail-open goldens (T-04) and covered by dedicated unit
//! assertions instead. The concrete `RallyError` conversion lives in `rally-cli`
//! (it cannot live here — `RallyError` is `rally-cli`-private); this module
//! freezes the SHAPE and the mapping contract.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Wire protocol version. Bumped only on a breaking envelope change. The ping
/// reply carries this; a client seeing an incompatible version fails
/// immediately with typed `IncompatibleWire` and never falls back to direct.
// v8: enter collision diagnostics carry caller evidence and a session-aware guard.
// v9: bounded reads so a routed client never asks for the whole ledger in one
// reply: `SessionPresenceFacts`, `FactsPage`, `FactsByEventId` (locate),
// `RecentFacts` (recent), `ReplyFacts` (locate reply status), `FactsOfKinds`
// (backlog) and `SessionViewFacts` (managed-session list).
pub const WIRE_VERSION: u32 = 9;

/// Hard cap on a single request/response line. A longer line is a framing
/// error (or an abuse) and maps to the transport-error class (R7): the daemon
/// rejects it with a structured error and closes the connection.
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// One request line on the wire. The whole struct serialises to a single
/// `\n`-terminated JSON line.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StoreRequest {
    /// Protocol version the client speaks. The daemon rejects a mismatch as a
    /// transport error (R7) rather than attempting a best-effort dispatch.
    pub wire_version: u32,
    /// The client's already-resolved engagement label (L9). `None` = room
    /// default; the daemon never reads its own env to fill this.
    #[serde(default)]
    pub engagement: Option<String>,
    /// Client wall-clock deadline for starting a mutating operation, expressed
    /// as Unix epoch milliseconds. The daemon rejects an expired mutation as
    /// [`StoreErrorKind::NotStarted`] before any durable side effect. A lock
    /// acquired exactly at the boundary is released before that reply.
    /// Read-only requests leave this unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_unix_ms: Option<u64>,
    /// Client-relative mutation start budget in milliseconds. The daemon takes
    /// the minimum of this budget, the absolute deadline, its own connection
    /// bound, and monotonic time elapsed since request receipt. Paired with the
    /// absolute field so queue delay is consumed without letting a backward
    /// wall-clock step extend work already accepted by the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation_budget_ms: Option<u64>,
    /// The store operation to perform.
    pub op: StoreOp,
}

impl StoreRequest {
    /// Construct a request stamped with the current [`WIRE_VERSION`].
    pub fn new(engagement: Option<String>, op: StoreOp) -> Self {
        Self {
            wire_version: WIRE_VERSION,
            engagement,
            deadline_unix_ms: None,
            mutation_budget_ms: None,
            op,
        }
    }
}

/// Filter for a bounded "newest facts" read (`rally recent`).
///
/// The caller supplies the clock and the decay policy (`now_secs`,
/// `half_life_secs`, `archive_floor`) so a daemon answers exactly as the
/// direct path would, whatever its own clock or config.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RecentQuery {
    /// Keep only these kinds (empty = any kind not excluded).
    #[serde(default)]
    pub kinds: Vec<String>,
    /// Drop these kinds (applied after `kinds`).
    #[serde(default)]
    pub exclude_kinds: Vec<String>,
    /// Keep only facts authored by this tool id.
    #[serde(default)]
    pub tool: Option<String>,
    /// Keep only facts addressed to this target.
    #[serde(default)]
    pub target: Option<String>,
    /// Inclusive lower bound on `created_at`, RFC 3339.
    #[serde(default)]
    pub since: Option<String>,
    /// Inclusive upper bound on `created_at`, RFC 3339.
    #[serde(default)]
    pub until: Option<String>,
    /// Maximum rows returned.
    pub limit: usize,
    /// Re-include facts that decayed below the archive floor.
    #[serde(default)]
    pub include_archived: bool,
    /// Caller's clock (unix seconds) for the archive floor.
    pub now_secs: i64,
    /// Recency-decay half-life, seconds.
    pub half_life_secs: i64,
    /// Archive floor weight.
    pub archive_floor: f64,
}

/// Optional caller projection controls; old peers ignore this additive field.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct CallerProjectionRequest {
    /// Exclusive sequence cursor for the addressed page (newest first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<i64>,
    /// Enter's read cursor, for an exact attention count before trimming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_since: Option<i64>,
    /// Enter's relevance filter for peer claims.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Let inbox reuse the store's filesystem probe when paging preserves its inputs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reuse_inbox_probe: bool,
    /// Optional bounded batch input for read-only inbox rendering. A peer
    /// without this extension returns the ordinary single-target page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inbox_targets: Vec<String>,
}

/// The closed set of ROUTED store operations — exactly one variant per
/// `RoomStore` `pub(crate)` method classified `routed` (touches `facts.db`).
/// LOCAL methods (pure accessors + `cursors.json` file ops) are intentionally
/// ABSENT: the routed client answers them from its own local state without a
/// round-trip (see the classification table on `RoomStore` in
/// `rally-cli/src/store.rs`).
///
/// Internally tagged on `"kind"`: an unknown kind fails deserialisation, which
/// is the closed-enum guarantee.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
// Each variant is documented; the payload fields (`fact`, `tool`, `read_seq`,
// …) are self-describing, so field-level docs are allowed here.
#[allow(missing_docs)]
pub enum StoreOp {
    /// `RoomStore::append_fact(fact)` → `AppendOutcome`.
    AppendFact { fact: Value },
    /// `RoomStore::append_fact_verified(fact)` → `AppendOutcome`.
    AppendFactVerified { fact: Value },
    /// `RoomStore::append_state_transition_verified(fact)` → `AppendOutcome`.
    AppendStateTransitionVerified { fact: Value },
    /// `RoomStore::append_session_fact_if_context(fact, expected)` →
    /// `ConditionalAppendOutcome` (`NotApplied` = context conflict).
    AppendSessionFactIfContext {
        fact: Value,
        expected_context_version: Option<u64>,
    },
    /// `RoomStore::facts()` → `Vec<Fact>`.
    Facts,
    /// Presence facts stamped with one session id, answered as
    /// [`StoreOk::Facts`]. Scoped so a large ledger cannot overflow one reply.
    SessionPresenceFacts { session_id: String },
    /// Every fact with this exact `event_id`, answered as [`StoreOk::Facts`]
    /// (normally zero or one row). Point read for `rally locate`, so a lookup
    /// never ships the whole ledger. v9.
    FactsByEventId { event_id: String },
    /// The newest facts matching [`RecentQuery`], newest first, at most
    /// `query.limit` rows. Answered as [`StoreOk::Facts`]. v9.
    RecentFacts { query: RecentQuery },
    /// Facts needed to state an item's reply status: the item, every fact
    /// whose `ref` names it, and any retraction of those. Answered as
    /// [`StoreOk::Facts`]. v9.
    ReplyFacts { event_id: String },
    /// The union of original items, their replies and retractions for a
    /// batch of exact ids. Additive v9 operation; older daemons reject it
    /// and clients recover through one paged canonical fact read.
    BatchReplyFacts { event_ids: Vec<String> },
    /// Every fact of one of `kinds` (any on-disk spelling), unfiltered by
    /// retraction or decay, in seq order. Answered as [`StoreOk::Facts`].
    /// Used for the backlog listing. v9.
    FactsOfKinds { kinds: Vec<String> },
    /// What the managed-session list needs: every `session` fact plus each
    /// tool's newest non-system `presence` fact. Answered as
    /// [`StoreOk::Facts`]. v9.
    SessionViewFacts,
    /// One bounded page of the ledger: facts with `seq > after_seq` in seq
    /// order, sized to fit `max_bytes` (clamped below [`MAX_LINE_BYTES`]).
    /// Always carries at least one fact when any remain. Reply is
    /// [`StoreOk::FactsPage`].
    FactsPage { after_seq: i64, max_bytes: usize },
    /// Repository-wide claim lifecycle facts across every engagement. Used by
    /// exact-session close so its effect and reported released claims agree.
    RepoWideClaimLifecycleFacts,
    /// `RoomStore::rebuild_claim_index()` → `()`.
    RebuildClaimIndex,
    /// `RoomStore::renew_claim_lease(claim_id, lease_expires_at, caller, expected)` →
    /// `RenewClaimLeaseOutcome` with an optional typed append outcome.
    RenewClaimLease {
        claim_id: String,
        lease_expires_at: String,
        /// Stable client-generated mutation id used for query/remedy/retry.
        event_id: String,
        /// Client-generated causal thread retained across routed dispatch.
        thread_id: String,
        /// Client-fixed occurrence timestamp; the daemon never regenerates it.
        created_at: String,
        /// Tool asserted by the process requesting renewal. Optional at the
        /// serde boundary so a missing field is decoded and refused by the
        /// authority check rather than synthesized from the claim.
        #[serde(default)]
        caller_tool: Option<String>,
        /// Protocol session asserted by the caller. `None` is valid only for a
        /// legacy claim whose owner session is also absent.
        #[serde(default)]
        caller_session_id: Option<String>,
        /// Session observed on the claim by the caller before dispatch. The
        /// daemon verifies it still matches instead of deriving authority from
        /// `claim_id`.
        #[serde(default)]
        expected_owner_session_id: Option<String>,
    },
    /// `RoomStore::session_facts_with_context_version()` →
    /// `(Vec<Fact>, Option<u64>)`.
    SessionFactsWithContextVersion,
    /// Exact active managed-session fact for one session id. The daemon may
    /// scan full history internally, but the reply is bounded to zero or one
    /// fact so task finalization remains available in large routed rooms.
    ActiveSessionFact { session_id: String },
    /// Current lead for implicit presence. Additive v9 operation.
    ProjectedLead,
    /// `RoomStore::snapshot()` (== `snapshot_with_archived(false)`) and
    /// `RoomStore::snapshot_with_archived(include_archived)` → `RoomSnapshot`.
    SnapshotWithArchived { include_archived: bool },
    /// Bounded pre-write context for `rally enter`. The daemon scans durable
    /// facts internally but returns only the projection and exact telemetry
    /// guards needed by the caller, so ledger size cannot overflow one reply.
    SnapshotForEnter {
        tool: String,
        build_id: String,
        from_session_id: String,
        presence_evidence: Vec<String>,
        session_alias: Option<String>,
    },
    /// Target-scoped obligation projection. Counts remain exact while rows are
    /// caller-bounded, so one peer cannot make every daemon snapshot fail.
    SnapshotForObligationTarget {
        tool: String,
        row_limit: usize,
        include_archived: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        projection: Option<CallerProjectionRequest>,
    },
    /// Engagement-selected snapshot. `StoreRequest::engagement` is required;
    /// run/path narrowing happens before projection, while a path separately
    /// joins repository-wide live collision claims.
    SnapshotScoped {
        run_id: Option<String>,
        path: Option<String>,
        include_archived: bool,
        include_presence_only: bool,
    },
    /// `RoomStore::snapshot_with_readers_archived(include_archived)` →
    /// `RoomSnapshot` (with reader receipts projected).
    SnapshotWithReadersArchived { include_archived: bool },
    /// `RoomStore::last_checkpoint_seq(tool)` → `i64`.
    LastCheckpointSeq { tool: String },
    /// Stable client-built read fact plus its coalescing position →
    /// `ConditionalAppendOutcome`.
    MaybeAppendReadCheckpoint { fact: Value, read_seq: i64 },
    /// `RoomStore::project_read_receipts(max_seq)` → `Vec<ReadReceipt>`.
    ProjectReadReceipts { max_seq: i64 },
    /// Liveness + identity probe (NOT a `RoomStore` method). Reply is
    /// [`StoreOk::Pong`]; the client verifies `repo_root` matches its own and
    /// `wire_version` is one it speaks before routing (L7, ADR-02).
    Ping,
}

impl StoreOp {
    /// Whether dispatch can create or update durable room state.
    ///
    /// This closed classification is shared by the client deadline stamper and
    /// daemon deadline enforcer so a new mutating wire operation cannot silently
    /// bypass the O25 no-late-commit contract.
    pub fn is_mutating(&self) -> bool {
        match self {
            Self::AppendFact { .. }
            | Self::AppendFactVerified { .. }
            | Self::AppendStateTransitionVerified { .. }
            | Self::AppendSessionFactIfContext { .. }
            | Self::RebuildClaimIndex
            | Self::RenewClaimLease { .. }
            | Self::MaybeAppendReadCheckpoint { .. } => true,
            Self::Facts
            | Self::SessionPresenceFacts { .. }
            | Self::FactsByEventId { .. }
            | Self::RecentFacts { .. }
            | Self::ReplyFacts { .. }
            | Self::BatchReplyFacts { .. }
            | Self::FactsOfKinds { .. }
            | Self::SessionViewFacts
            | Self::FactsPage { .. }
            | Self::RepoWideClaimLifecycleFacts
            | Self::SessionFactsWithContextVersion
            | Self::ActiveSessionFact { .. }
            | Self::ProjectedLead
            | Self::SnapshotWithArchived { .. }
            | Self::SnapshotForEnter { .. }
            | Self::SnapshotForObligationTarget { .. }
            | Self::SnapshotScoped { .. }
            | Self::SnapshotWithReadersArchived { .. }
            | Self::LastCheckpointSeq { .. }
            | Self::ProjectReadReceipts { .. }
            | Self::Ping => false,
        }
    }
}

/// One response line on the wire: either the op succeeded ([`StoreOk`]) or it
/// failed ([`StoreError`]). Externally tagged so a reply is unambiguously one
/// or the other.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreResponse {
    /// The op succeeded; payload mirrors the op's `Result::Ok`.
    Ok(StoreOk),
    /// The op failed; carries the wire error for boundary reconstruction.
    Err(StoreError),
}

/// The success payload, mirroring each [`StoreOp`]'s `Result::Ok` type. Leaf
/// payloads are `Value` for the same crate-layering reason as [`StoreOp`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
// Variants documented; payload fields are self-describing (see [`StoreOp`]).
#[allow(missing_docs)]
pub enum StoreOk {
    /// Typed `AppendOutcome`.
    AppendFact { outcome: Value },
    /// Typed `AppendOutcome`.
    AppendFactVerified { outcome: Value },
    /// Typed `AppendOutcome`.
    AppendStateTransitionVerified { outcome: Value },
    /// Typed `ConditionalAppendOutcome` (`not_applied` or committed outcome).
    AppendSessionFactIfContext { result: Value },
    /// `Vec<Fact>`.
    Facts { facts: Vec<Value> },
    /// One page of facts in seq order. `next_after_seq` is the last seq in the
    /// page when more facts remain, `None` on the final page.
    FactsPage {
        facts: Vec<Value>,
        next_after_seq: Option<i64>,
    },
    /// `()`.
    RebuildClaimIndex,
    /// Typed `RenewClaimLeaseOutcome`.
    RenewClaimLease { outcome: Value },
    /// `(Vec<Fact>, Option<u64>)`.
    SessionFactsWithContextVersion {
        facts: Vec<Value>,
        context_version: Option<u64>,
    },
    /// Zero or one exact active managed-session fact.
    ActiveSessionFact { fact: Option<Value> },
    /// Exact projected lead, without room rows.
    ProjectedLead { lead: Option<String> },
    /// `RoomSnapshot` plus an optional server-captured snapshot-cache
    /// fingerprint. `None` is compatible but never cacheable by a v5 client.
    Snapshot {
        snapshot: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fingerprint: Option<Value>,
    },
    /// Bounded pre-write context for `rally enter`.
    SnapshotForEnter {
        snapshot: Value,
        duplicate_squad_recorded: bool,
        has_other_active_session: bool,
        unmanaged_agent_recorded: bool,
        has_managed_session: bool,
        presence_recorded_for_session: bool,
        last_presence_build_id: Option<String>,
        binary_drift_recorded: bool,
    },
    /// `RoomSnapshot` (readers projected).
    SnapshotWithReaders { snapshot: Value },
    /// `i64`.
    LastCheckpointSeq { seq: i64 },
    /// Typed `ConditionalAppendOutcome`.
    MaybeAppendReadCheckpoint { result: Value },
    /// `Vec<ReadReceipt>`.
    ProjectReadReceipts { receipts: Vec<Value> },
    /// Ping reply: the daemon's identity for the client's pre-route check.
    Pong {
        repo_root: String,
        pid: u32,
        wire_version: u32,
    },
}

/// A structured store error, mirroring a `RallyError` across the wire with
/// exit-code parity (G8). The boundary in `rally-cli` reconstructs the concrete
/// `RallyError` from `kind`; `code` is the redundant exit code for assertions.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StoreError {
    /// Redundant with `kind`'s exit code; carried for cheap assertion.
    pub code: u8,
    /// Which `RallyError` variant to reconstruct at the boundary.
    pub kind: StoreErrorKind,
    /// Rendered error message (the `Display` text of the original error).
    pub message: String,
    /// Stable canonical event id for OutcomeUnknown query/retry handling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// Durable phase at which certainty was lost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
}

/// Closed tag selecting which `RallyError` variant the boundary reconstructs.
/// `Io`/`Json` lose their `source` over the wire and reconstruct as
/// `RallyError::Command` (same exit code 1); `Transport` is the R7 class with
/// no direct-path equivalent.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreErrorKind {
    /// → `RallyError::Usage` (exit 2).
    Usage,
    /// → `RallyError::NotFound` (exit 3).
    NotFound,
    /// → `RallyError::Command` (exit 1).
    Command,
    /// → `RallyError::Message` (exit 1).
    Message,
    /// `RallyError::Io`/`Json` collapsed for the wire → reconstruct as
    /// `RallyError::Command` (exit 1, source dropped).
    Internal,
    /// The request deadline elapsed before any durable side effect. A
    /// provisional mutation lock is released before this reply; safe to retry.
    NotStarted,
    /// Canonical mutation started but exact readback did not complete.
    /// `StoreError::event_id` and `phase` carry the structured recovery data;
    /// the client renders the shell-safe query remedy.
    OutcomeUnknown,
    /// Client and daemon speak incompatible semantic reply contracts. Never
    /// fall back to direct ownership for this error.
    IncompatibleWire,
    /// R7 transport class (timeout / reset / oversized line / version or
    /// repo_root mismatch). No direct-path equivalent → reconstruct as
    /// `RallyError::Command` (exit 1) with remedy text.
    Transport,
}

impl StoreError {
    /// Build a [`StoreError`] with the exit `code` implied by `kind`.
    pub fn new(kind: StoreErrorKind, message: impl Into<String>) -> Self {
        Self {
            code: kind.exit_code(),
            kind,
            message: message.into(),
            event_id: None,
            phase: None,
        }
    }

    /// A typed canonical mutation whose outcome requires an event-id query.
    pub fn outcome_unknown(
        event_id: impl Into<String>,
        phase: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        let mut error = Self::new(StoreErrorKind::OutcomeUnknown, message);
        error.event_id = Some(event_id.into());
        error.phase = Some(phase.into());
        error
    }

    /// A transport-class error (R7) with the standard remedy text.
    pub fn transport(message: impl Into<String>) -> Self {
        Self::new(StoreErrorKind::Transport, message)
    }
}

impl StoreErrorKind {
    /// The CLI exit code this kind maps to at the `rally-cli` boundary — the
    /// exit-code-parity contract (G8).
    pub fn exit_code(self) -> u8 {
        match self {
            StoreErrorKind::Usage => 2,
            StoreErrorKind::NotFound => 3,
            StoreErrorKind::NotStarted => 4,
            StoreErrorKind::Command
            | StoreErrorKind::Message
            | StoreErrorKind::Internal
            | StoreErrorKind::OutcomeUnknown
            | StoreErrorKind::IncompatibleWire
            | StoreErrorKind::Transport => 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caller_paging_request_is_additive_in_both_directions() {
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum OldOp {
            SnapshotForObligationTarget {
                tool: String,
                row_limit: usize,
                include_archived: bool,
            },
        }
        let old = serde_json::json!({"kind":"snapshot_for_obligation_target", "tool":"worker", "row_limit":20, "include_archived":false});
        let new: StoreOp = serde_json::from_value(old.clone()).unwrap();
        assert!(matches!(
            new,
            StoreOp::SnapshotForObligationTarget {
                projection: None,
                ..
            }
        ));
        let mut current = old;
        current["projection"] =
            serde_json::json!({"before":42,"attention_since":5,"paths":["src"]});
        let OldOp::SnapshotForObligationTarget {
            tool,
            row_limit,
            include_archived,
        } = serde_json::from_value(current).unwrap();
        assert_eq!(tool, "worker");
        assert_eq!(row_limit, 20);
        assert!(!include_archived);
    }

    #[test]
    fn request_round_trips_through_a_single_line() {
        let mut req = StoreRequest::new(
            Some("alpha".to_string()),
            StoreOp::MaybeAppendReadCheckpoint {
                fact: serde_json::json!({
                    "event_id": "read-request",
                    "tool": "claude_code:01"
                }),
                read_seq: 42,
            },
        );
        req.deadline_unix_ms = Some(1_786_291_200_000);
        req.mutation_budget_ms = Some(2_750);
        let line = serde_json::to_string(&req).unwrap();
        assert!(!line.contains('\n'));
        let back: StoreRequest = serde_json::from_str(&line).unwrap();
        assert_eq!(back.wire_version, WIRE_VERSION);
        assert_eq!(back.engagement.as_deref(), Some("alpha"));
        assert_eq!(back.deadline_unix_ms, Some(1_786_291_200_000));
        assert_eq!(back.mutation_budget_ms, Some(2_750));
        matches!(
            back.op,
            StoreOp::MaybeAppendReadCheckpoint { read_seq: 42, .. }
        );
    }

    #[test]
    fn o26_wire_v9_round_trips_all_query_controls() {
        assert_eq!(WIRE_VERSION, 9);
        let req = StoreRequest::new(
            Some("engagement-alpha".to_string()),
            StoreOp::SnapshotScoped {
                run_id: Some("audit-run".to_string()),
                path: Some("crates/rally-cli/src/store.rs".to_string()),
                include_archived: true,
                include_presence_only: false,
            },
        );
        let back: StoreRequest =
            serde_json::from_str(&serde_json::to_string(&req).unwrap()).unwrap();
        match back.op {
            StoreOp::SnapshotScoped {
                run_id,
                path,
                include_archived,
                include_presence_only,
            } => {
                assert_eq!(run_id.as_deref(), Some("audit-run"));
                assert_eq!(path.as_deref(), Some("crates/rally-cli/src/store.rs"));
                assert!(include_archived);
                assert!(!include_presence_only);
            }
            other => panic!("unexpected op: {other:?}"),
        }

        let fingerprint = serde_json::json!({
            "generation": 2,
            "segments_fingerprint": [],
            "facts_db_mtime_ns": 0,
            "log_index_text": ""
        });
        let response = StoreResponse::Ok(StoreOk::Snapshot {
            snapshot: serde_json::json!({"max_seq": 0}),
            fingerprint: Some(fingerprint.clone()),
        });
        match serde_json::from_str::<StoreResponse>(&serde_json::to_string(&response).unwrap())
            .unwrap()
        {
            StoreResponse::Ok(StoreOk::Snapshot {
                fingerprint: Some(actual),
                ..
            }) => assert_eq!(actual, fingerprint),
            other => panic!("snapshot fingerprint did not round-trip: {other:?}"),
        }

        let compatible_without_fingerprint: StoreResponse =
            serde_json::from_str(r#"{"ok":{"kind":"snapshot","snapshot":{"max_seq":0}}}"#).unwrap();
        assert!(matches!(
            compatible_without_fingerprint,
            StoreResponse::Ok(StoreOk::Snapshot {
                fingerprint: None,
                ..
            })
        ));

        let active_session = StoreRequest::new(
            Some("engagement-alpha".to_string()),
            StoreOp::ActiveSessionFact {
                session_id: "managed-worker-01".to_string(),
            },
        );
        let active_session_back: StoreRequest =
            serde_json::from_str(&serde_json::to_string(&active_session).unwrap()).unwrap();
        assert!(matches!(
            active_session_back.op,
            StoreOp::ActiveSessionFact { ref session_id }
                if session_id == "managed-worker-01"
        ));
        let active_response = StoreResponse::Ok(StoreOk::ActiveSessionFact {
            fact: Some(serde_json::json!({"event_id": "session-fact"})),
        });
        assert!(matches!(
            serde_json::from_str::<StoreResponse>(
                &serde_json::to_string(&active_response).unwrap()
            )
            .unwrap(),
            StoreResponse::Ok(StoreOk::ActiveSessionFact { fact: Some(_) })
        ));

        let enter = StoreRequest::new(
            Some("engagement-alpha".to_string()),
            StoreOp::SnapshotForEnter {
                tool: "codex:01".to_string(),
                build_id: "0.2.7+candidate".to_string(),
                from_session_id: "sess:codex:01#live".to_string(),
                presence_evidence: vec!["observer_pid:42".to_string()],
                session_alias: Some("sess:parent:hook-uuid#live".to_string()),
            },
        );
        let enter_back: StoreRequest =
            serde_json::from_str(&serde_json::to_string(&enter).unwrap()).unwrap();
        assert!(matches!(
            enter_back.op,
            StoreOp::SnapshotForEnter {
                ref tool,
                ref build_id,
                ref from_session_id,
                ref presence_evidence,
                ref session_alias,
            } if tool == "codex:01"
                && build_id == "0.2.7+candidate"
                && from_session_id == "sess:codex:01#live"
                && presence_evidence == &["observer_pid:42"]
                && session_alias.as_deref() == Some("sess:parent:hook-uuid#live")
        ));

        let enter_response = StoreResponse::Ok(StoreOk::SnapshotForEnter {
            snapshot: serde_json::json!({"max_seq": 42}),
            duplicate_squad_recorded: true,
            has_other_active_session: true,
            unmanaged_agent_recorded: false,
            has_managed_session: true,
            presence_recorded_for_session: true,
            last_presence_build_id: Some("0.2.7+prior".to_string()),
            binary_drift_recorded: true,
        });
        let enter_response_back: StoreResponse =
            serde_json::from_str(&serde_json::to_string(&enter_response).unwrap()).unwrap();
        assert!(matches!(
            enter_response_back,
            StoreResponse::Ok(StoreOk::SnapshotForEnter {
                duplicate_squad_recorded: true,
                unmanaged_agent_recorded: false,
                binary_drift_recorded: true,
                ..
            })
        ));
    }

    #[test]
    fn unknown_op_kind_is_rejected() {
        let bad = r#"{"wire_version":1,"engagement":null,"op":{"kind":"not_a_real_op"}}"#;
        assert!(serde_json::from_str::<StoreRequest>(bad).is_err());
    }

    #[test]
    fn retired_lease_only_cleanup_op_is_rejected() {
        let retired = r#"{"wire_version":3,"engagement":null,"op":{"kind":"expire_claim_leases_at","now_rfc3339":"2000-01-01T00:00:00Z"}}"#;
        assert!(serde_json::from_str::<StoreRequest>(retired).is_err());
    }

    #[test]
    fn unknown_envelope_field_is_rejected() {
        let bad = r#"{"wire_version":1,"engagement":null,"op":{"kind":"facts"},"extra":1}"#;
        assert!(serde_json::from_str::<StoreRequest>(bad).is_err());
    }

    #[test]
    fn value_payload_carries_an_opaque_fact() {
        // Mirrors the rally-cli boundary: a Fact serialises to a Value here and
        // deserialises back losslessly on the other side.
        let outcome = serde_json::json!({
            "fact": {"event_id": "fact_x", "seq": 7},
            "committed": true,
            "projection_complete": false,
            "warnings": [{"code": "facts_db", "message": "injected"}]
        });
        let ok = StoreOk::AppendFact {
            outcome: outcome.clone(),
        };
        let line = serde_json::to_string(&StoreResponse::Ok(ok)).unwrap();
        let back: StoreResponse = serde_json::from_str(&line).unwrap();
        match back {
            StoreResponse::Ok(StoreOk::AppendFact { outcome: value }) => {
                assert_eq!(value, outcome)
            }
            other => panic!("unexpected reply: {other:?}"),
        }
    }

    #[test]
    fn ping_reply_carries_identity() {
        let ok = StoreOk::Pong {
            repo_root: "/repo".to_string(),
            pid: 1234,
            wire_version: WIRE_VERSION,
        };
        let line = serde_json::to_string(&StoreResponse::Ok(ok)).unwrap();
        let back: StoreResponse = serde_json::from_str(&line).unwrap();
        match back {
            StoreResponse::Ok(StoreOk::Pong {
                pid, wire_version, ..
            }) => {
                assert_eq!(pid, 1234);
                assert_eq!(wire_version, WIRE_VERSION);
            }
            other => panic!("unexpected reply: {other:?}"),
        }
    }

    #[test]
    fn error_exit_codes_match_the_parity_contract() {
        assert_eq!(StoreErrorKind::Usage.exit_code(), 2);
        assert_eq!(StoreErrorKind::NotFound.exit_code(), 3);
        assert_eq!(StoreErrorKind::Command.exit_code(), 1);
        assert_eq!(StoreErrorKind::Message.exit_code(), 1);
        assert_eq!(StoreErrorKind::Internal.exit_code(), 1);
        assert_eq!(StoreErrorKind::Transport.exit_code(), 1);
        assert_eq!(StoreErrorKind::NotStarted.exit_code(), 4);
        assert_eq!(StoreError::transport("gone").code, 1);
    }

    #[test]
    fn mutation_classification_is_closed_and_deadline_eligible() {
        assert!(
            StoreOp::AppendFact {
                fact: serde_json::json!({"event_id": "fact-o25"})
            }
            .is_mutating()
        );
        assert!(StoreOp::RebuildClaimIndex.is_mutating());
        assert!(!StoreOp::Facts.is_mutating());
        assert!(
            !StoreOp::SessionPresenceFacts {
                session_id: "s".into()
            }
            .is_mutating()
        );
        assert!(
            !StoreOp::FactsPage {
                after_seq: 0,
                max_bytes: 1
            }
            .is_mutating()
        );
        assert!(
            !StoreOp::FactsByEventId {
                event_id: "e".into()
            }
            .is_mutating()
        );
        assert!(
            !StoreOp::RecentFacts {
                query: RecentQuery::default()
            }
            .is_mutating()
        );
        assert!(
            !StoreOp::ReplyFacts {
                event_id: "e".into()
            }
            .is_mutating()
        );
        let batch = StoreOp::BatchReplyFacts {
            event_ids: vec!["quoted-'日本語".into(), "absent".into()],
        };
        assert!(!batch.is_mutating());
        assert_eq!(
            serde_json::to_value(
                serde_json::from_str::<StoreOp>(&serde_json::to_string(&batch).unwrap()).unwrap()
            )
            .unwrap(),
            serde_json::to_value(batch).unwrap()
        );
        assert!(!StoreOp::FactsOfKinds { kinds: vec![] }.is_mutating());
        assert!(!StoreOp::SessionViewFacts.is_mutating());
        assert!(!StoreOp::Ping.is_mutating());
    }
}
