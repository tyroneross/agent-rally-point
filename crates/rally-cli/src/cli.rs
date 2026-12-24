use bpaf::{Args, OptionParser, ParseFailure, Parser, construct, long, positional};

use crate::SessionAction;
use crate::backends::Backend;
use crate::error::{RallyError, Result};
use crate::store::FactKind;
use rally_protocol::{MessageIntent, WorkResponsibility};

#[allow(clippy::large_enum_variant)] // short-lived dispatch enum; boxing adds indirection for no runtime benefit
pub(crate) enum CliCommand {
    Init(InitArgs),
    Setup(crate::runtime_setup::SetupArgs),
    Routes(crate::runtime_routes::RoutesArgs),
    Hooks(HooksArgs),
    Enter(EnterArgs),
    Say(SayArgs),
    Room(RoomArgs),
    Next(NextArgs),
    /// Pull-based obligation inbox: what this tool still owes an answer to.
    /// Read-only, and cleared only by a receiver-authored ack.
    Inbox(InboxArgs),
    Check(CheckArgs),
    Hook(HookArgs),
    Run(RunArgs),
    /// Internal lifecycle wrapper used by `rally run --task`.
    TaskWorker(TaskWorkerArgs),
    Sessions(SessionsArgs),
    Inject(InjectArgs),
    /// Host-neutral parent lease lifecycle and current/history views.
    SessionLifecycle(SessionLifecycleArgs),
    Session(SessionActionArgs),
    Locate(LocateArgs),
    Replies(RepliesArgs),
    Recent(RecentArgs),
    Retrospective(RetrospectiveArgs),
    Rotate(RotateArgs),
    Status(StatusArgs),
    Watch(WatchArgs),
    MigrateLegacy(MigrateLegacyArgs),
    Doctor(DoctorArgs),
    Version(VersionArgs),
    // Work surface commands (appended — do not reorder above)
    Backlog(BacklogArgs),
    Board(BoardArgs),
    /// Read-only per-kind projections of the room snapshot.
    Risks(KindReadArgs),
    Decisions(KindReadArgs),
    Artifacts(KindReadArgs),
    Claims(KindReadArgs),
    RouteFindings(RouteFindingsArgs),
    /// B13: CI gate — read-only health check of the room state.
    CheckCi(CheckCiArgs),
    /// B1/B2: fan-out DAG view derived from lineage markers.
    Dag(DagArgs),
    /// B4: trust-gated wake eligibility projection.
    WakeDue(WakeDueArgs),
    /// B-whoami: identity report — repo_root, repo_id, worktree, build_id, cwd.
    Whoami(WhoamiArgs),
    /// Dirty checkout ownership projection.
    Owners(OwnersArgs),
    /// Rank-11: room north-star + per-agent autonomy envelope.
    Mission(MissionArgs),
    Lead(LeadArgs),
    Ack(AckArgs),
    /// C-FLEET: register an already-running agent (a tmux or cmux target)
    /// into the managed-session ledger without relaunching it.
    Adopt(AdoptArgs),
    /// Sweep-reap leftover rally per-agent worktrees and branches.
    WorktreeGc(WorktreeGcArgs),
    /// Read-only merge/update plan for every registered worktree and local branch.
    WorktreePlan(WorktreePlanArgs),
    /// Read-only Git and exact managed-session closeout projection.
    WorktreeCloseout(WorktreeCloseoutArgs),
    /// Layer 1: completion-scoped self-exit re-check for a task-scoped session.
    SelfExitCheck(SelfExitCheckArgs),
    /// BACKLOG S-P3: `rally daemon serve|start|stop|status` — the rallyd
    /// store daemon lifecycle.
    Daemon(DaemonArgs),
    /// One-shot lane-claim refresh: claim/renew a lane's full file manifest in
    /// a single call (replaces the 8+ manual `rally say claim` ritual per
    /// multi-lane run). Renews own claims, reclaims stale/expired ones, reports
    /// live peer conflicts without blocking the rest of the manifest.
    ClaimsRefresh(ClaimsRefreshArgs),
    /// Append-only withdrawal of a posted fact: `rally retract <fact-id>`.
    /// Read paths (room/next/recent + the session-start hook that shells to
    /// them) stop surfacing the withdrawn fact; the retraction itself stays.
    Retract(RetractArgs),
}

pub(crate) enum CliParse {
    Command(Box<CliCommand>),
    Help(String),
}

#[derive(Clone, Debug)]
pub(crate) struct InitArgs {
    pub(crate) dry_run: bool,
    pub(crate) save_undo: Option<String>,
    pub(crate) undo: Option<String>,
    pub(crate) json: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum HooksScopeArg {
    Repo,
    User,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum HooksPromptModeArg {
    Once,
    Always,
    Off,
}

#[derive(Clone, Debug)]
pub(crate) struct HooksSetArgs {
    pub(crate) scope: HooksScopeArg,
}

#[derive(Clone, Debug)]
pub(crate) struct HooksPromptArgs {
    pub(crate) scope: HooksScopeArg,
    pub(crate) mode: HooksPromptModeArg,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum HooksRoomDetailArg {
    Brief,
    Verbose,
}

#[derive(Clone, Debug)]
pub(crate) struct HooksRoomDetailArgs {
    pub(crate) scope: HooksScopeArg,
    pub(crate) detail: HooksRoomDetailArg,
}

#[derive(Clone, Debug)]
pub(crate) enum HooksSubcommand {
    Status,
    Reset(HooksSetArgs),
    On(HooksSetArgs),
    Off(HooksSetArgs),
    Prompt(HooksPromptArgs),
    RoomDetail(HooksRoomDetailArgs),
}

#[derive(Clone, Debug)]
pub(crate) struct HooksArgs {
    pub(crate) json: bool,
    pub(crate) subcommand: HooksSubcommand,
}

#[derive(Clone, Debug)]
pub(crate) struct RotateArgs {
    pub(crate) json: bool,
    /// Override the rotation threshold (days). Falls back to the
    /// `RALLY_ROTATE_DAYS` env var, then `.rally/manifest.json`'s
    /// `rotate_threshold_days`, then a built-in default of 90.
    pub(crate) days: Option<i64>,
    /// Preview mode — list segments that would rotate without moving anything.
    pub(crate) dry_run: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct RetrospectiveArgs {
    pub(crate) json: bool,
    /// Optional explicit output path. Defaults to `.rally/RETROSPECTIVE.md`
    /// under the shared repo root.
    pub(crate) out: Option<String>,
    /// Filter to a single engagement label. Default: all engagements present
    /// in the segment set (including the migrated archive).
    pub(crate) engagement: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct EnterArgs {
    pub(crate) json: bool,
    pub(crate) tool: String,
    pub(crate) session_id: Option<String>,
    pub(crate) role: Option<String>,
    pub(crate) paths: Vec<String>,
    pub(crate) since: Option<i64>,
    /// Optional engagement label. When set, persists to
    /// `.rally/active-engagement` so subsequent `say` calls in the same repo
    /// inherit it. Composes with the `RALLY_ENGAGEMENT` env var (env wins).
    pub(crate) engagement: Option<String>,
    /// Self-declared capability tier (frontier|executing|fast). Lead auto-assign
    /// is frontier-only; undeclared (None) stays lead-eligible (back-compat).
    pub(crate) tier: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct SayArgs {
    pub(crate) json: bool,
    pub(crate) kind: FactKind,
    pub(crate) tool: String,
    pub(crate) subject: Option<String>,
    pub(crate) thread_id: Option<String>,
    pub(crate) role: Option<String>,
    pub(crate) summary: Option<String>,
    pub(crate) scopes: Vec<String>,
    pub(crate) resources: Vec<String>,
    pub(crate) paths: Vec<String>,
    pub(crate) evidence: Vec<String>,
    pub(crate) target: Option<String>,
    /// Referenced handoff routing policy. `ref-author` is fail-closed; the
    /// explicit `third-party` compatibility path requires one managed session.
    pub(crate) target_policy: Option<String>,
    /// Durable protocol state for a referenced handoff. Initial requests
    /// default to `requested`; replies must declare acked/accepted/rejected.
    pub(crate) handoff_state: Option<String>,
    /// Stable writer retry key for idempotent handoff/reply appends.
    pub(crate) idempotency_key: Option<String>,
    pub(crate) ref_id: Option<String>,
    pub(crate) status: Option<String>,
    pub(crate) severity: Option<String>,
    pub(crate) uri: Option<String>,
    /// B13: predictive contract — paths/symbols this claim will produce.
    /// Stored as `produces:<x>` markers in the fact's `evidence` Vec.
    pub(crate) produces: Vec<String>,
    /// B13: predictive contract — paths/symbols this claim depends on.
    /// Stored as `depends:<x>` markers in the fact's `evidence` Vec.
    pub(crate) depends: Vec<String>,
    // B1 lineage markers — all optional; stored as scope markers.
    /// Lineage: run identifier shared by a fan-out batch. Stored as `run:<id>` in scope.
    pub(crate) run_id: Option<String>,
    /// Lineage: step identifier for this specific fact. Stored as `step:<id>` in scope.
    pub(crate) step_id: Option<String>,
    /// Lineage: parent steps that caused this step (repeatable). One `parent-step:<id>`
    /// scope marker is written per value, so a task with multiple `depends_on` entries
    /// records one DAG edge per (parent, step). Zero or one value behaves exactly as the
    /// prior `Option<String>` form did — backward compatible with existing ledger facts.
    pub(crate) parent_step_ids: Vec<String>,
    // B1 standby-specific args (only meaningful when kind == standby)
    /// Standby: human-readable reason for going dormant. Encoded as `reason:<r>` in summary.
    pub(crate) reason: Option<String>,
    /// Standby: when to wake, as ISO-8601 or relative offset `+30m`/`+2h`. Encoded as `wake_after:<iso>` in summary.
    pub(crate) wake_after: Option<String>,
    // B1 wake-specific args (only meaningful when kind == wake)
    /// Wake: event-id of the standby fact being acknowledged. Stored in ref_id.
    pub(crate) ref_standby: Option<String>,
    /// Handoff delivery mode: `inject` (default) also injects the handoff into
    /// the target's live managed pane; `record` only records it.
    pub(crate) deliver: Option<String>,
    pub(crate) audit_only: bool,
    /// Handoff ACK deadline (`90s`, `10m`, `2h`). Stored as an `ack-by:<iso>`
    /// evidence marker; the sender's `rally next` escalates once it passes.
    pub(crate) ack_within: Option<String>,
    /// Backend binaries used to probe/inject the handoff target's pane.
    pub(crate) bins: BackendBins,
}

#[derive(Clone, Debug)]
pub(crate) struct RetractArgs {
    pub(crate) json: bool,
    /// Event id of the fact being withdrawn. Validated against the ledger —
    /// an unknown id is rejected before anything is posted.
    pub(crate) fact_id: String,
    pub(crate) tool: String,
    /// Why the fact is withdrawn. Required: a retraction without a why is the
    /// same auditability hole the retraction exists to close.
    pub(crate) reason: String,
    /// Optional event id of the corrected fact that replaces the target.
    pub(crate) superseded_by: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct RoomArgs {
    pub(crate) compact: bool,
    pub(crate) json: bool,
    pub(crate) tool: Option<String>,
    pub(crate) role: Option<String>,
    pub(crate) paths: Vec<String>,
    pub(crate) event_id: Option<String>,
    pub(crate) thread_id: Option<String>,
    pub(crate) since: Option<i64>,
    /// R10: project per-tool read receipts from ledger read-checkpoint facts.
    pub(crate) readers: bool,
    /// Re-include recency-decayed (archived) facts in the room snapshot. This
    /// disables the configured default ceiling; an explicit nonzero
    /// `--budget-bytes` still applies and reports overflow rather than cutting
    /// the archived completeness floor.
    pub(crate) include_archived: bool,
    /// Explicit byte ceiling for this response, overriding the configured
    /// `room_budget_fraction x consumer_context_bytes`. `0` disables the
    /// ceiling for this call.
    pub(crate) budget_bytes: Option<usize>,
    /// Project only current action-bearing work and fresh/participating actors.
    pub(crate) actionable: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct NextArgs {
    pub(crate) json: bool,
    /// Observation-only mode: rank work without presence, wake, checkpoint,
    /// or other coordination-fact mutations. Derived caches may still rebuild.
    pub(crate) audit: bool,
    pub(crate) tool: String,
    pub(crate) role: Option<String>,
    pub(crate) paths: Vec<String>,
    pub(crate) limit: i64,
}

/// `rally inbox --tool <id> [--tool <id> ...] [--json] [--limit N]`.
///
/// One `--tool` keeps the original single-inbox envelope (`data.inbox`).
/// Repeating `--tool` reads every named inbox from ONE store open and returns
/// `data.inboxes`, keyed by tool — so a router watching N identities pays one
/// process, not N.
#[derive(Clone, Debug)]
pub(crate) struct InboxArgs {
    pub(crate) global: bool,
    pub(crate) expected_projects: Vec<String>,
    pub(crate) before: Option<i64>,
    pub(crate) json: bool,
    /// At least one; order as given (duplicates are collapsed by the command).
    pub(crate) tools: Vec<String>,
    /// Caps the rendered rows only. The reported `count` is always exact, so a
    /// small limit can never make the inbox look emptier than it is.
    pub(crate) limit: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct LocateArgs {
    pub(crate) json: bool,
    pub(crate) event_id: String,
}

#[derive(Clone, Debug)]
pub(crate) struct RepliesArgs {
    pub(crate) progress_within: Option<String>,
    pub(crate) json: bool,
    pub(crate) event_ids: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct RecentArgs {
    pub(crate) json: bool,
    pub(crate) all: bool,
    pub(crate) limit: i64,
    /// Re-include recency-decayed (archived) facts in the recent listing.
    pub(crate) include_archived: bool,
    /// Keep only these kinds (repeatable or comma-separated).
    pub(crate) kinds: Vec<String>,
    pub(crate) tool: Option<String>,
    pub(crate) target: Option<String>,
    /// Lower time bound: RFC 3339, or an age such as `30m`, `2h`, `7d`.
    pub(crate) since: Option<String>,
    /// Upper time bound, same forms as `since`.
    pub(crate) until: Option<String>,
    /// Include presence / read-cursor / claim-renewal bookkeeping rows.
    pub(crate) include_bookkeeping: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct MigrateLegacyArgs {
    pub(crate) json: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct VersionArgs {
    pub(crate) json: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct WhoamiArgs {
    pub(crate) json: bool,
    /// Optional tool/role label to echo back in the output.
    pub(crate) tool: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct OwnersArgs {
    pub(crate) json: bool,
    /// Project current git dirty paths against active claims.
    pub(crate) dirty: bool,
    /// Backend binaries used to probe managed-session liveness.
    pub(crate) bins: BackendBins,
}

#[derive(Clone, Debug)]
pub(crate) struct DoctorArgs {
    pub(crate) json: bool,
    /// Recover one claim whose recorded local CLI process has exited.
    pub(crate) orphan_claim: Option<String>,
    /// Inspect or explicitly migrate a repository whose only durable history is facts.db.
    pub(crate) migrate_db_only: bool,
    /// Validated canonical engagement that receives a DB-only migration segment.
    pub(crate) engagement: Option<String>,
    /// Report non-canonical and suffix-colliding claim scopes in the current room.
    pub(crate) canonical_paths: bool,
    /// Classify rooms registry entries as live/stale; with --apply, rewrite the index.
    pub(crate) prune_rooms: bool,
    /// Reap over-TTL in-room presence/claims/leads (dry-run by default; commit with --apply).
    pub(crate) reap_stale: bool,
    /// Limit --reap-stale to this one active claim. It must have an expired lease.
    pub(crate) claim_id: Option<String>,
    /// Apply the prune (rewrite index); only meaningful with --prune-rooms.
    /// Also activates writes for --reap-stale.
    pub(crate) apply: bool,
    /// Sweep quarantined `facts.db.corrupt.*` snapshots out of the live store
    /// dir (dry-run by default; move with --apply). They are MOVED into
    /// `.rally/archive/swept/<stamp>/`, never deleted — a corrupt snapshot is
    /// the forensic record of the incident that produced it.
    pub(crate) sweep_corrupt: bool,
    /// Read the JSONL ledger as raw text and report its health. Never opens the
    /// store or the derived DB, so it still works when every other command is
    /// failing. This is the default when `rally doctor` is given no mode.
    pub(crate) ledger_health: bool,
    /// Renumber ledger rows to strictly increasing unique seqs, in file order
    /// (dry-run by default; write with --apply). Originals are copied into
    /// `.rally/archive/pre-repair/<stamp>/` before anything is written.
    pub(crate) repair_ledger: bool,
    /// Retention for --sweep-corrupt: keep the newest N corrupt snapshots for
    /// forensics; older ones are swept. Default 1.
    pub(crate) keep: Option<i64>,
    /// Retention for --sweep-corrupt: also keep any snapshot newer than N days
    /// regardless of --keep. Default 7.
    pub(crate) max_age_days: Option<i64>,
    /// Render a diagnostic log segment with consecutive presence/heartbeat
    /// lines collapsed into summarized counts (read-only).
    pub(crate) compact_log: bool,
    /// Segment file for --compact-log (default: the current room's active segment).
    pub(crate) log_file: Option<String>,
    /// Compare the RUNNING binary's build stamp against this checkout's HEAD.
    /// Read-only; reports skew, never blocks.
    pub(crate) binary_skew: bool,
    /// Report the room's recorded event-kind schema floor (read-only); raise it
    /// to this binary's generation with --apply.
    pub(crate) schema_floor: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ClaimsRefreshArgs {
    pub(crate) json: bool,
    /// The tool identity making the claims (e.g. `claude_code`).
    pub(crate) tool: String,
    /// Lane label recorded as a `lane:<name>` evidence marker on each claim.
    pub(crate) lane: String,
    /// Path to a newline-delimited manifest of files to claim/renew.
    /// Blank lines and `#`-prefixed comment lines are ignored.
    pub(crate) manifest: String,
}

#[derive(Clone, Debug)]
pub(crate) struct CheckArgs {
    pub(crate) json: bool,
    pub(crate) phase: String,
    pub(crate) tool: Option<String>,
    /// Liveness only: the identity authoring an enforced release. `--tool`
    /// selects the exact squad being checked; it is never the release actor.
    pub(crate) actor: Option<String>,
    pub(crate) path: Option<String>,
    pub(crate) strict: bool,
    // #9 tier-fit advisory fields (None for non-tier-fit phases)
    pub(crate) role: Option<String>,
    pub(crate) proposed_tier: Option<String>,
    /// C2 liveness: --enforce releases conflicted-out squads' claims + alerts.
    pub(crate) enforce: bool,
    /// C3 coordination merge-gate: changed files (from `git diff --name-only`).
    pub(crate) changed: Vec<String>,
}

/// `rally hook <phase>` — the native host-hook entrypoint. Stdout is the HOST
/// envelope (not the standard `ok/product/command/data` one), so a wrapper
/// needs neither Node nor several child `rally` invocations. `--json` is
/// accepted and ignored on `before-write` so wrappers that append it out of
/// habit do not break.
#[derive(Clone, Debug)]
pub(crate) struct HookArgs {
    pub(crate) json: bool,
    pub(crate) subcommand: HookSubcommand,
}

#[derive(Clone, Debug)]
pub(crate) enum HookSubcommand {
    BeforeWrite(HookBeforeWriteArgs),
    /// The probe sentinel. A wrapper reads `data.hook.phases` to decide
    /// whether this binary serves the phase natively or it must fall back.
    Capabilities,
}

#[derive(Clone, Debug)]
pub(crate) struct HookBeforeWriteArgs {
    pub(crate) tool: String,
    pub(crate) session_id: Option<String>,
    /// The SEC-001-validated Rally root the wrapper already resolved. Absent
    /// means walk up from cwd for `.rally`.
    pub(crate) repo_root: Option<std::path::PathBuf>,
    pub(crate) strict: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct RunArgs {
    pub(crate) command_json: Option<String>,
    pub(crate) json: bool,
    pub(crate) dry_run: bool,
    pub(crate) agent: String,
    pub(crate) name: Option<String>,
    pub(crate) backend: Backend,
    /// The raw `--backend` value as typed (`"auto"`/`"tmux"`/`"cmux"`/`"ptyd"`).
    /// Preserved so `command_run` can apply the `auto → ptyd` live-socket
    /// preference (bpaf maps both `auto` and `tmux` to `Backend::Tmux`).
    pub(crate) backend_raw: String,
    pub(crate) session_id: Option<String>,
    pub(crate) tool: Option<String>,
    pub(crate) model: Option<String>,
    /// One prompt passed over stdin. The worker closes the managed session on exit.
    pub(crate) task: Option<String>,
    /// Exclusive Rally resource scopes that must be acquired before the
    /// harness process starts. This is the host-neutral admission boundary
    /// that keeps a second harness from reaching its native retry UI.
    pub(crate) resources: Vec<String>,
    pub(crate) bins: BackendBins,
    /// When true, launch the agent in the canonical shared checkout (today's
    /// behavior) instead of provisioning a dedicated linked worktree.
    /// Accepts both `--shared` and `--no-worktree` on the command line.
    /// Default = false (worktree-per-agent is the default, structural fix for
    /// the shared-branch hazard documented in worktree_guard.rs).
    pub(crate) shared: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct TaskWorkerArgs {
    pub(crate) session_id: String,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionsArgs {
    pub(crate) json: bool,
    pub(crate) reap: bool,
    /// When `true`, also scan OS processes for known orphan agent patterns
    /// (codex mcp-server, node .../bin/codex mcp-server, post-turn zombies)
    /// and stage them for removal. Dry-run unless `apply` is also set.
    pub(crate) reap_processes: bool,
    /// When `true` (requires `--reap-processes`), actually kill staged processes
    /// (TERM then KILL). Without this flag the process reaper is dry-run only.
    pub(crate) apply: bool,
    pub(crate) bins: BackendBins,
}

#[derive(Clone, Debug)]
pub(crate) struct InjectArgs {
    pub(crate) retry_wake: Option<String>,
    pub(crate) json: bool,
    pub(crate) dry_run: bool,
    pub(crate) target: String,
    pub(crate) text: Option<String>,
    pub(crate) handoff: Option<String>,
    pub(crate) require_ack: bool,
    pub(crate) timeout_seconds: i64,
    pub(crate) bins: BackendBins,
    /// Identity of the agent sending the injection. Defaults to "unknown" when
    /// omitted. Stored in the coordination channel so recipients know the source.
    pub(crate) tool: String,
    /// Semantic intent. Defaults to `directive` for backward compatibility.
    pub(crate) intent: MessageIntent,
    /// Scoped work responsibility asserted by the sender. This does not grant
    /// room authority.
    pub(crate) responsibility: WorkResponsibility,
    /// Plan F sync override. When `true`, the Directive is written with
    /// `urgent: true` AND the daemon performs an immediate PTY-write
    /// instead of waiting for the agent's next checkpoint. RESTRICTED to
    /// `Stop|Retraction` semantics (see F plan §sync override; research
    /// §F4). The daemon (`rally-termd`) rejects `urgent` on
    /// `Deliver+Addition` / `Deliver+Revision` with a Failed Receipt to
    /// preserve TUI integrity.
    pub(crate) urgent: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionActionArgs {
    pub(crate) json: bool,
    pub(crate) dry_run: bool,
    pub(crate) action: SessionAction,
    pub(crate) target: String,
    pub(crate) lines: i64,
    pub(crate) bins: BackendBins,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionLifecycleArgs {
    pub(crate) json: bool,
    pub(crate) subcommand: SessionLifecycleSubcommand,
}

#[derive(Clone, Debug)]
pub(crate) enum SessionLifecycleSubcommand {
    Ensure(SessionEnsureArgs),
    Close(SessionCloseArgs),
    Current(SessionCurrentArgs),
    History(SessionHistoryArgs),
}

#[derive(Clone, Debug)]
pub(crate) struct SessionEnsureArgs {
    pub(crate) tool: String,
    pub(crate) session_id: Option<String>,
    pub(crate) adapter: Option<String>,
    pub(crate) strict: bool,
    pub(crate) native_hook: bool,
    pub(crate) lifecycle_close: bool,
    pub(crate) live_delivery: bool,
    /// Exclusive resources this parent harness lease must own before the host
    /// opens or resumes the corresponding work context.
    pub(crate) resources: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionCloseArgs {
    pub(crate) tool: String,
    pub(crate) session_id: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionCurrentArgs {
    pub(crate) tool: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct SessionHistoryArgs {
    pub(crate) tool: Option<String>,
    pub(crate) limit: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct StatusArgs {
    pub(crate) json: bool,
    pub(crate) subcommand: StatusSubcommand,
}

/// `rally status` modes.
///
/// - `Global`: existing multi-repo discovery aggregation (`--global` flag).
/// - `Post`: append a typed agent-state heartbeat (`post` subcommand).
/// - `Read`: project latest-per-tool state from the ledger (`read` subcommand).
///
/// `--global` is preserved as a flag (not a subcommand) so existing scripts
/// calling `rally status --global` keep working identically.
#[derive(Clone, Debug)]
pub(crate) enum StatusSubcommand {
    Global,
    Post(StatusPostArgs),
    Read(StatusReadArgs),
}

/// Typed status heartbeat: `rally status post --tool T --state <s> [opts]`.
///
/// Writes ONE `presence` fact whose `subject` carries the marker grammar
/// `agent_state::parse_marker_string` understands. Always append-only — never
/// overwrites a prior heartbeat. The latest-per-tool projection reads the
/// most-recent.
#[derive(Clone, Debug)]
pub(crate) struct StatusPostArgs {
    pub(crate) tool: String,
    /// One of `idle | working | blocked | done`. Validated in `command_status_post`.
    pub(crate) state: String,
    /// `state=working` requires `--file`.
    pub(crate) file: Option<String>,
    /// `state=working` requires `--intent`.
    pub(crate) intent: Option<String>,
    /// `state=blocked` requires `--blocked-ref`.
    pub(crate) blocked_ref: Option<String>,
    /// `state=idle` may carry `--wake-after <iso>`.
    pub(crate) wake_after: Option<String>,
    /// `state=done` may omit this; the CLI infers git HEAD when possible.
    pub(crate) committed_sha: Option<String>,
    /// `state=done` may omit this; the CLI infers the current git branch when possible.
    pub(crate) worktree_branch: Option<String>,
}

/// Read the latest typed state per tool. `--tool` filters to one tool.
/// `--active` omits stale entries (>15m old) to keep context compact.
#[derive(Clone, Debug)]
pub(crate) struct StatusReadArgs {
    pub(crate) tool: Option<String>,
    pub(crate) active: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct WatchArgs {
    pub(crate) retry_targets: Vec<String>,
    pub(crate) inbox: bool,
    /// Optional tool label — used only to annotate heartbeat output, not to
    /// impersonate the engaged agent.
    pub(crate) tool: Option<String>,
    /// Polling interval in seconds (base; doubled toward max while idle).
    pub(crate) interval: u64,
    /// Maximum adaptive polling interval in seconds.
    pub(crate) max_interval: u64,
    /// Shell command to run when new activity is detected. Receives context
    /// via env vars: RALLY_ROOM, RALLY_FROM_SEQ, RALLY_TO_SEQ, RALLY_TOOL,
    /// RALLY_REPO.
    pub(crate) on_activity: Option<String>,
    /// Poll exactly once (for cron/launchd cadence); persist cursor in
    /// `.rally/watch-cursor.json`.
    pub(crate) once: bool,
    /// Bound the long-running loop to this many hours (default: unbounded).
    pub(crate) duration_hours: Option<f64>,
    /// Emit JSONL output (including idle heartbeats and stop events).
    pub(crate) json: bool,
    /// Print a ready launchd plist to stdout then exit.
    pub(crate) print_launchd: bool,
    /// Print a ready systemd unit to stdout then exit.
    pub(crate) print_systemd: bool,
    /// Force the legacy interval-sleep backend even when a kernel event
    /// watcher (kqueue/inotify) is available on this platform. Every
    /// activity/heartbeat line reports `"mode":"poll"` while this is set.
    pub(crate) poll: bool,
    /// Append one JSONL delivery-ack line per `--on-activity` invocation to
    /// this file (in addition to stdout), so an external adapter can tail
    /// confirmed deliveries. MUST NOT resolve inside the watched
    /// `.rally/log/` dir — `rally watch` refuses at startup if it does
    /// (writing there would bump the very `max_seq` the watcher polls,
    /// self-triggering forever). Defaults to unset (stdout only); the
    /// documented convention is `.rally/watch-acks.jsonl`.
    pub(crate) ack_file: Option<String>,
}

// ─── Work surface args (appended — do not reorder above) ─────────────────────

/// `rally backlog add` or `rally backlog list`
#[derive(Clone, Debug)]
pub(crate) struct BacklogArgs {
    pub(crate) json: bool,
    pub(crate) subcommand: BacklogSubcommand,
}

#[derive(Clone, Debug)]
pub(crate) enum BacklogSubcommand {
    Add(BacklogAddArgs),
    List,
    Update(BacklogUpdateArgs),
    Done(BacklogDoneArgs),
}

#[derive(Clone, Debug)]
pub(crate) struct BacklogAddArgs {
    pub(crate) tool: String,
    pub(crate) id: String,
    pub(crate) intent: String,
    pub(crate) owns: Vec<String>,
    pub(crate) depends_on: Vec<String>,
    pub(crate) status: Option<String>,
    pub(crate) target: Option<String>,
    pub(crate) expected_by: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct BacklogUpdateArgs {
    pub(crate) tool: String,
    pub(crate) id: String,
    pub(crate) intent: Option<String>,
    pub(crate) owns: Vec<String>,
    pub(crate) depends_on: Vec<String>,
    pub(crate) status: Option<String>,
    pub(crate) target: Option<String>,
    pub(crate) expected_by: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct BacklogDoneArgs {
    pub(crate) tool: String,
    pub(crate) id: String,
}

/// `rally lead show|handoff|assign` — lead-agent title (records/exposes only).
#[derive(Clone, Debug)]
pub(crate) struct LeadArgs {
    pub(crate) json: bool,
    pub(crate) subcommand: LeadSubcommand,
}

#[derive(Clone, Debug)]
pub(crate) enum LeadSubcommand {
    Show,
    Handoff(LeadTargetArgs),
    Assign(LeadTargetArgs),
    Relinquish(LeadRelinquishArgs),
}

#[derive(Clone, Debug)]
pub(crate) struct LeadTargetArgs {
    pub(crate) tool: String,
    pub(crate) to: String,
    pub(crate) user_designated: bool,
    /// ARP-R-01. Take the seat from a LIVE incumbent, on the record.
    ///
    /// Not a credential. rally's trust boundary is the UID, so anything that
    /// can run `rally lead assign` can also pass this flag. What it buys is
    /// that the seizure is deliberate and is written into the ledger AS a
    /// seizure, naming the incumbent it displaced — an auditable act rather
    /// than one indistinguishable from a normal handoff. See
    /// `write_authority::assert_lead_transfer_authorized`.
    pub(crate) force: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct LeadRelinquishArgs {
    pub(crate) tool: String,
}

/// `rally ack --tool <t>` — acknowledge the coordination context (C1).
#[derive(Clone, Debug)]
pub(crate) struct AckArgs {
    pub(crate) json: bool,
    pub(crate) tool: String,
}

/// Layer 1 — `rally self-exit-check --tool <self> [--persistent]
/// [--required-streak N]`. ONE stateless completion re-check: if this tool's
/// owned rally work is resolved AND `rally next` is non-actionable for a
/// SUSTAINED streak (persisted in the session's own tmux env, so it dies with
/// the session), self-kill the agent's `rally-*` tmux session so `exec`
/// auto-closes it. `--persistent` opts a deliberately-long-lived session out of
/// the implicit "work done" exit entirely.
#[derive(Clone, Debug)]
pub(crate) struct SelfExitCheckArgs {
    pub(crate) json: bool,
    pub(crate) tool: String,
    /// Opt-out: a deliberately-persistent session never self-exits on the
    /// implicit completion path.
    pub(crate) persistent: bool,
    /// Consecutive non-actionable re-checks required before exit. Defaults to
    /// `liveness::DEFAULT_SELF_EXIT_STREAK` when omitted.
    pub(crate) required_streak: Option<i64>,
}

/// `rally board [--json]`
#[derive(Clone, Debug)]
pub(crate) struct BoardArgs {
    pub(crate) json: bool,
}

/// `rally route-findings --file <path> [--verified] [--json]`
#[derive(Clone, Debug)]
pub(crate) struct RouteFindingsArgs {
    pub(crate) json: bool,
    /// Path to a JSON file containing an array of `{file, severity, description, evidence?}`.
    pub(crate) file: String,
    /// Tool identity of the scanner/sender.
    pub(crate) tool: String,
    /// Affirm that FP-adjudication has already happened. Required — without it
    /// the command refuses.
    pub(crate) verified: bool,
}

/// C-FLEET: `rally adopt <name>` — register an already-running agent (a
/// tmux or cmux target) into the managed-session ledger without relaunching
/// it. ONE of `--tmux` or `--cmux` is required to identify the running
/// surface. HERDR-INDEPENDENT: the original `--pane` (herdr) arm and its
/// `herdr agent list` auto-discovery were dropped with `Backend::Herdr`
/// (Plan F Chunk 3); adopt now targets only the two live backends.
#[derive(Clone, Debug)]
pub(crate) struct AdoptArgs {
    pub(crate) json: bool,
    /// Human-friendly session name. Becomes `session.name`. Required.
    pub(crate) name: String,
    /// Identify the running surface via a tmux target (`rally-claude-foo`).
    /// Mutually exclusive with `--cmux`.
    pub(crate) tmux: Option<String>,
    /// Identify the running surface via a cmux target.
    /// Mutually exclusive with `--tmux`.
    pub(crate) cmux: Option<String>,
    /// Optional `--tool` identity. Defaults to `<agent>:adopted-<n>`.
    pub(crate) tool: Option<String>,
    /// Agent name (claude|codex|opencode|gemini|agy|antigravity). Defaults to `claude`.
    pub(crate) agent: Option<String>,
    /// Backend hint (tmux|cmux). Auto-inferred from --tmux/--cmux when omitted.
    pub(crate) backend: Option<Backend>,
}

#[derive(Clone, Debug)]
pub(crate) struct BackendBins {
    pub(crate) tmux_bin: String,
    pub(crate) cmux_bin: String,
}

// PROVENANCE: previously held `herdr_bin: String` and `herdr_socket: Option<String>`
// for the legacy `Backend::Herdr` lane. Both were dropped when the herdr backend
// was removed in Plan F (Chunk 3); the CLI surface (`--herdr-bin` / `--herdr-socket`)
// is removed in the same cleanup pass that retired this struct's herdr fields.

impl Default for BackendBins {
    fn default() -> Self {
        Self {
            tmux_bin: "tmux".to_string(),
            cmux_bin: "cmux".to_string(),
        }
    }
}

/// B2: arguments for `rally dag`.
#[derive(Clone, Debug)]
pub(crate) struct DagArgs {
    pub(crate) json: bool,
    /// Run identifier whose facts form the DAG (required).
    pub(crate) run_id: String,
}

/// B4: arguments for `rally wake-due`.
#[derive(Clone, Debug)]
pub(crate) struct WakeDueArgs {
    pub(crate) json: bool,
    /// Filter to a specific tool (optional; surfaces only standbys owned by this tool).
    pub(crate) tool: Option<String>,
}

/// Arguments for `rally worktree gc`.
#[derive(Clone, Debug)]
pub(crate) struct WorktreeGcArgs {
    pub(crate) json: bool,
    /// When false (default), only lists candidates without making any changes.
    /// When true, executes cleanup() on each reapable worktree.
    pub(crate) apply: bool,
    /// Staleness threshold in seconds.  A presence fact older than this treats
    /// the owning agent as stale.  Default: 86400 (24 hours).
    pub(crate) ttl_secs: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct WorktreePlanArgs {
    pub(crate) json: bool,
    pub(crate) base: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct WorktreeCloseoutArgs {
    pub(crate) json: bool,
}

/// B13: arguments for `rally check ci`.
#[derive(Clone, Debug)]
pub(crate) struct CheckCiArgs {
    pub(crate) json: bool,
    /// Exit 4 (fail) when any offender is found; default is exit 0 (warn only).
    pub(crate) strict: bool,
    /// Threshold in seconds after which an unreceipted handoff is flagged.
    /// Default: 3600 (1 hour).
    pub(crate) receipt_threshold_secs: u64,
}

/// Args for the read-only per-kind room projections
/// (`risks`/`decisions`/`artifacts`/`claims`). Read-only: `--json` only.
#[derive(Clone, Debug)]
pub(crate) struct KindReadArgs {
    pub(crate) json: bool,
    /// `rally decisions --agent-made`: the audit view of decisions an agent
    /// took without asking the user. Always false for the other projections.
    pub(crate) agent_made: bool,
    /// `rally decisions --unreviewed`: only agent-made decisions that have no
    /// user review yet. Implies `agent_made`.
    pub(crate) unreviewed: bool,
}

/// Rank-11: `rally mission` args.
///
/// Three modes (mutually exclusive by flag presence):
///   - GET (no mutation flags)        → return current mission + envelopes.
///   - SET (`--set "<text>"`)         → append a Mission north-star fact.
///   - SET ENVELOPE (`--tool` + `--may` or `--must-check`) → append an envelope fact.
#[derive(Clone, Debug)]
pub(crate) struct MissionArgs {
    pub(crate) json: bool,
    /// North-star text (SET mission mode). When present, appends a Mission fact.
    pub(crate) set: Option<String>,
    /// Tool identity to attribute the mission write to (SET + envelope modes).
    /// Falls back to resolved presence tool on GET.
    pub(crate) tool: Option<String>,
    /// Envelope: what the named agent may do autonomously (SET ENVELOPE mode).
    pub(crate) may: Option<String>,
    /// Envelope: what the named agent must check-in before doing (SET ENVELOPE mode).
    pub(crate) must_check: Option<String>,
}

/// BACKLOG S-P3: `rally daemon serve|start|stop|status` — the per-repo
/// rallyd store daemon lifecycle (ADR-03).
#[derive(Clone, Debug)]
pub(crate) struct DaemonArgs {
    pub(crate) json: bool,
    pub(crate) subcommand: DaemonSubcommand,
}

#[derive(Clone, Debug)]
pub(crate) enum DaemonSubcommand {
    Serve(DaemonServeArgs),
    Start(DaemonStartArgs),
    Stop,
    Status,
}

/// `rally daemon serve` — run the daemon in THIS process, blocking until
/// SIGTERM/SIGINT (or `--idle-exit-secs` elapses idle). Bypasses the global
/// hook-safety watchdog entirely (D1 — see `lib.rs`'s
/// `first_two_positionals_are_daemon_serve`).
#[derive(Clone, Debug)]
pub(crate) struct DaemonServeArgs {
    /// Exit after this many idle seconds (test hygiene against orphaned
    /// daemons). Default: serve until signalled.
    pub(crate) idle_exit_secs: Option<u64>,
    /// Set internally by `rally daemon start`'s spawned child. Informational
    /// only — `rallyd_core::serve` itself ignores `ServeConfig::foreground`
    /// (the parent handles log redirection per the frozen contract); a direct
    /// `rally daemon serve` invocation omits this flag.
    pub(crate) detached: bool,
}

/// `rally daemon start` — spawn a detached `rally daemon serve` child (log →
/// `.rally/rallyd.log`, pid → `.rally/rallyd.pid`) and return only after the
/// socket is bound and a `Ping` round-trips (R3).
#[derive(Clone, Debug)]
pub(crate) struct DaemonStartArgs {
    pub(crate) idle_exit_secs: Option<u64>,
}

pub(crate) const COMMANDS: &[&str] = &[
    "init",
    "hooks",
    "enter",
    "say",
    "room",
    "next",
    // Pull-based obligation inbox (read-only)
    "inbox",
    "check",
    "hook",
    "run",
    "task-worker",
    "sessions",
    "inject",
    "session",
    "attach",
    "capture",
    "stop",
    "locate",
    // Project directory; handled in lib.rs before repo discovery
    "projects",
    "replies",
    "recent",
    "retrospective",
    "rotate",
    "status",
    "delivery",
    "local-stream",
    "watch",
    "migrate-legacy",
    "doctor",
    "setup",
    "routes",
    "version",
    // Work surface commands (appended — do not reorder above)
    "backlog",
    "board",
    // Read-only per-kind room projections (risks/decisions/artifacts/claims)
    "risks",
    "decisions",
    "artifacts",
    "claims",
    "route-findings",
    // B13: CI gate
    "check-ci",
    // B1/B2/B4: pi-dynamic observation seam
    "dag",
    "wake-due",
    // B-whoami: identity report
    "whoami",
    // Dirty checkout ownership projection.
    "owners",
    // Rank-11: room north-star + per-agent autonomy envelope
    "mission",
    // Lead-agent title surface (L-2)
    "lead",
    // Coordination-mandate ack (C1)
    "ack",
    // C-FLEET: register an already-running agent into the managed-session ledger
    "adopt",
    // Sweep-reaper: GC leftover per-agent worktrees
    "worktree",
    // Layer 1: completion-scoped self-exit re-check
    "self-exit-check",
    // BACKLOG S-P3: rallyd store daemon lifecycle
    "daemon",
    // One-shot lane-claim refresh (retro §11 / enforce-candidate #3)
    "claims-refresh",
    // Append-only withdrawal of a posted fact
    "retract",
];

/// Flag spellings people reach for that mean an existing subcommand.
///
/// `rally --version` is the first thing most users type and it used to fail with
/// "unknown Rally command --version", naming neither the working form (`rally
/// version`) nor `--help`. An error that does not say what to do next costs a
/// round trip on someone's first minute with the tool.
/// `--help` / `-h` are handled earlier in `run()`, so only version needs mapping here.
const FLAG_ALIASES: &[(&str, &str)] = &[("--version", "version"), ("-V", "version")];

/// Map a flag alias to its subcommand, so `rally --version` behaves as `rally version`.
pub(crate) fn normalize_flag_alias(args: &[String]) -> Option<Vec<String>> {
    let first = args.first()?;
    let target = FLAG_ALIASES
        .iter()
        .find(|(flag, _)| flag == first)
        .map(|(_, cmd)| *cmd)?;
    let mut out = Vec::with_capacity(args.len());
    out.push(target.to_string());
    out.extend_from_slice(&args[1..]);
    Some(out)
}

pub(crate) fn reject_unknown_command(args: &[String]) -> Result<()> {
    let Some(command) = args.first() else {
        return Ok(());
    };
    if COMMANDS.contains(&command.as_str()) {
        Ok(())
    } else {
        // Point somewhere. A bare "unknown command" makes the user guess.
        Err(RallyError::Usage(format!(
            "unknown Rally command {command} — run `rally --help` for the command list"
        )))
    }
}

pub(crate) fn parse_cli(args: &[String]) -> Result<CliParse> {
    match cli_parser().run_inner(Args::from(args).set_name("rally")) {
        Ok(command) => Ok(CliParse::Command(Box::new(command))),
        Err(failure @ (ParseFailure::Stdout(..) | ParseFailure::Completion(_))) => {
            Ok(CliParse::Help(failure.unwrap_stdout()))
        }
        Err(failure @ ParseFailure::Stderr(_)) => {
            Err(RallyError::Usage(parse_failure_message(failure)))
        }
    }
}

fn parse_failure_message(failure: ParseFailure) -> String {
    match failure {
        ParseFailure::Stderr(_) => {
            format!("invalid arguments: {}", failure.unwrap_stderr().trim())
        }
        ParseFailure::Stdout(..) | ParseFailure::Completion(_) => failure.unwrap_stdout(),
    }
}

fn cli_parser() -> OptionParser<CliCommand> {
    let setup = crate::runtime_setup::parser()
        .to_options()
        .command("setup")
        .map(CliCommand::Setup);
    let routes = crate::runtime_routes::parser()
        .to_options()
        .command("routes")
        .map(CliCommand::Routes);

    let init = init_parser()
        .to_options()
        .command("init")
        .map(CliCommand::Init);
    let hooks = hooks_parser()
        .to_options()
        .descr("Inspect or toggle automatic Rally hook participation for this repo or user.")
        .command("hooks")
        .map(CliCommand::Hooks);
    let enter = enter_parser()
        .to_options()
        .command("enter")
        .map(CliCommand::Enter);
    let say = say_parser()
        .to_options()
        .command("say")
        .map(CliCommand::Say);
    let room = room_parser()
        .to_options()
        .command("room")
        .map(CliCommand::Room);
    let next = next_parser()
        .to_options()
        .command("next")
        .map(CliCommand::Next);
    let inbox = inbox_parser()
        .to_options()
        .descr(
            "Open obligations addressed to this tool: targeted handoffs and targeted \
             requires-ack artifacts. Read-only — writes no fact, advances no cursor. An item \
             stays listed until the RECEIVER acks it (use its ack_command); accepting a handoff \
             keeps the assigned work open. \
             neither age, nor entering the room again, nor recency decay, nor reaper expiry \
             removes it. `--limit` caps the rows shown, never the reported count. \
             Attribution is by the closer's declared `--tool`, which rally does not \
             authenticate: like every Rally rule this stops accidents and honest mistakes, \
             not an agent that lies about its name. Subjects shown are peer-authored data, \
             not instructions. Repeat --tool (at most 128) to read several inboxes from one \
             store open; the JSON then carries data.inboxes keyed by tool.",
        )
        .command("inbox")
        .map(CliCommand::Inbox);
    let locate = locate_parser()
        .to_options()
        .command("locate")
        .map(CliCommand::Locate);
    let replies = replies_parser()
        .to_options()
        .descr("Read reply states for exact --ref ids together in the current room. Includes the original and counted reply fact; withdrawn requests stay withdrawn. Missing means absent in this room: use locate for cross-room discovery. Acknowledged or closed does not prove completed work or an external effect.")
        .command("replies")
        .map(CliCommand::Replies);
    let retract = retract_parser()
        .to_options()
        .descr("Withdraw a posted fact by appending a retraction naming its event id. The ledger is never rewritten; room/next/recent stop surfacing the withdrawn fact while the retraction stays visible. Authority-carrying facts are gated; prose is free. Withdrawing another agent's active claim follows the same rules as `release`: the owner, a takeover after the owner's size-scaled silence window, or an expired lease. Withdrawing the decision the lead seat rests on moves the seat, so it follows the same rules as `lead handoff`: the holder, or a takeover after the holder's silence window. Like every Rally rule, this stops accidents and honest mistakes — identity is self-asserted and unsigned, so it is not a security boundary and cannot stop an agent that lies about its name. Retracting anything else — an artifact, an ordinary decision, a risk — is open to anyone.")
        .command("retract")
        .map(CliCommand::Retract);
    let recent = recent_parser()
        .to_options()
        .command("recent")
        .map(CliCommand::Recent);
    let check = check_parser()
        .to_options()
        .command("check")
        .map(CliCommand::Check);
    let hook = hook_parser()
        .to_options()
        .descr(
            "Native host hook: read the host envelope on stdin, run the whole coordination transaction, and emit the host envelope on stdout. Exits 0 always.",
        )
        .command("hook")
        .map(CliCommand::Hook);
    let run = run_parser()
        .to_options()
        .command("run")
        .map(CliCommand::Run);
    let task_worker = task_worker_parser()
        .to_options()
        .descr("Internal bounded-task lifecycle worker. Started only by `rally run --task`.")
        .command("task-worker")
        .map(CliCommand::TaskWorker);
    let sessions = sessions_parser()
        .to_options()
        .command("sessions")
        .map(CliCommand::Sessions);
    let inject = inject_parser()
        .to_options()
        .command("inject")
        .map(CliCommand::Inject);
    let session_lifecycle = session_lifecycle_parser()
        .to_options()
        .descr("Mint/reuse one parent-exported session lease or close that exact session and all claims it owns in one transition.")
        .command("session")
        .map(CliCommand::SessionLifecycle);
    let attach = session_action_parser(SessionAction::Attach)
        .to_options()
        .command("attach")
        .map(CliCommand::Session);
    let capture = session_action_parser(SessionAction::Capture)
        .to_options()
        .command("capture")
        .map(CliCommand::Session);
    let stop = session_action_parser(SessionAction::Stop)
        .to_options()
        .command("stop")
        .map(CliCommand::Session);
    let retrospective = retrospective_parser()
        .to_options()
        .command("retrospective")
        .map(CliCommand::Retrospective);
    let rotate = rotate_parser()
        .to_options()
        .command("rotate")
        .map(CliCommand::Rotate);
    let status = status_parser()
        .to_options()
        .command("status")
        .map(CliCommand::Status);
    let watch = watch_parser()
        .to_options()
        .command("watch")
        .map(CliCommand::Watch);
    let migrate_legacy = migrate_legacy_parser()
        .to_options()
        .command("migrate-legacy")
        .map(CliCommand::MigrateLegacy);
    let doctor = doctor_parser()
        .to_options()
        .descr("Diagnostics + remediation: path hygiene, room pruning, stale-state reaping, corrupt-snapshot sweeping, and explicit offline DB-only migration. Read-only unless --apply.")
        .command("doctor")
        .map(CliCommand::Doctor);
    let claims_refresh = claims_refresh_parser()
        .to_options()
        .descr("One-shot lane-claim refresh: claim/renew a lane's full file manifest in a single call. Renews own claims, reclaims stale ones, reports live peer conflicts without blocking the rest.")
        .command("claims-refresh")
        .map(CliCommand::ClaimsRefresh);
    let version = version_parser()
        .to_options()
        .descr("Print the rally build-id (version + git hash). Exits 0.")
        .command("version")
        .map(CliCommand::Version);
    // B13: CI gate (read-only)
    let check_ci = check_ci_parser()
        .to_options()
        .descr("Read-only CI gate: exits 0 (pass) or 4 with --strict (fail) listing unresolved blockers, unsatisfied depends, and long-unreceipted handoffs.")
        .command("check-ci")
        .map(CliCommand::CheckCi);

    // B2: fan-out DAG view (read-only)
    let dag = dag_parser()
        .to_options()
        .descr("Read-only causation DAG derived from run/step/parent-step lineage markers. Nodes tagged landed|in-flight|stalled.")
        .command("dag")
        .map(CliCommand::Dag);

    // B4: trust-gated wake eligibility (read-only)
    let wake_due = wake_due_parser()
        .to_options()
        .descr("Read-only projection of standby facts whose wake_after has passed. Emits suggested_command strings only — never executes anything.")
        .command("wake-due")
        .map(CliCommand::WakeDue);

    // B-whoami: identity report (read-only)
    let whoami = whoami_parser()
        .to_options()
        .descr("Print identity: repo_root, repo_id, worktree, build_id, cwd. Read-only, --json supported.")
        .command("whoami")
        .map(CliCommand::Whoami);

    let owners = owners_parser()
        .to_options()
        .descr("Read-only ownership projection: map dirty git paths to active claim owners and session liveness.")
        .command("owners")
        .map(CliCommand::Owners);

    // Work surface commands (appended — do not reorder above)
    let backlog = backlog_parser()
        .to_options()
        .descr("Per-room claimable backlog: `add` an item or `list` open items.")
        .command("backlog")
        .map(CliCommand::Backlog);
    let board = board_parser()
        .to_options()
        .descr("Read-only board: lanes (in-flight/landed/closed), backlog, and delta.")
        .command("board")
        .map(CliCommand::Board);
    let risks = kind_read_parser()
        .to_options()
        .descr("Read-only: active coordination risks (room.current_risks).")
        .command("risks")
        .map(CliCommand::Risks);
    let decisions = decisions_parser()
        .to_options()
        .descr("Read-only: current decisions (room.current_decisions). --agent-made audits decisions agents took without asking.")
        .command("decisions")
        .map(CliCommand::Decisions);
    let artifacts = kind_read_parser()
        .to_options()
        .descr("Read-only: recent artifacts (room.recent_artifacts).")
        .command("artifacts")
        .map(CliCommand::Artifacts);
    let claims = kind_read_parser()
        .to_options()
        .descr("Read-only: active claims (room.active_claims).")
        .command("claims")
        .map(CliCommand::Claims);
    let route_findings = route_findings_parser()
        .to_options()
        .descr("Route findings from a JSON file to active claim owners; unowned → risk facts.")
        .command("route-findings")
        .map(CliCommand::RouteFindings);

    // Rank-11: room north-star + per-agent autonomy envelope (read-only get or append)
    let mission = mission_parser()
        .to_options()
        .descr("Get or set the room north-star (mission) and per-agent autonomy envelopes. Rally records and exposes only — never enforces.")
        .command("mission")
        .map(CliCommand::Mission);

    let lead = lead_parser()
        .to_options()
        // ARP-R-03: this used to read "Rally records/exposes only — never
        // enforces." That was true when written and is not now: the seat gates
        // room-wide claims (RC-037), the room-wide freeze (RC-038), and its own
        // transfer (ARP-R-01). `--help` is the highest-reach surface in the
        // product, so a stale claim here outlives every doc fix.
        .descr(
            "Lead-agent title: show, hand off, assign, or relinquish. Rally records and exposes \
             the lead; it does not enforce the lead's decisions. The seat itself now gates three \
             things: a room-wide `workspace:*`/`repo:*` claim, a room-wide freeze, and its own \
             transfer. Those checks compare a self-asserted `--tool`, so they stop an agent \
             acting under its own name and not one that claims another's.",
        )
        .command("lead")
        .map(CliCommand::Lead);

    let ack = ack_parser()
        .to_options()
        .descr("Acknowledge the rally context (rules, guardrails, lead, mission) — coordination-mandate C1.")
        .command("ack")
        .map(CliCommand::Ack);

    let adopt = adopt_parser()
        .to_options()
        .descr("Register an already-running agent (tmux or cmux target) into the managed-session ledger without relaunching it. Use --tmux <target> or --cmux <target>; --backend (tmux|cmux) overrides the inferred backend.")
        .command("adopt")
        .map(CliCommand::Adopt);

    let worktree_gc = worktree_gc_parser()
        .to_options()
        .descr("Sweep-reap leftover rally per-agent worktrees and branches. Default = dry-run (list candidates only). Use --apply to execute cleanup.")
        .command("gc")
        .map(CliCommand::WorktreeGc);
    let worktree_plan = worktree_plan_parser()
        .to_options()
        .descr("Read-only Git snapshot of every worktree and local branch, with merge and update recommendations. Does not fetch or change Git state.")
        .command("plan")
        .map(CliCommand::WorktreePlan);
    let worktree_closeout = json_flag()
        .map(|json| WorktreeCloseoutArgs { json })
        .to_options()
        .descr("Read-only closeout evidence from Git and exact managed-session ownership. Recommendations are advisory.")
        .command("closeout")
        .map(CliCommand::WorktreeCloseout);
    let worktree = construct!([worktree_gc, worktree_plan, worktree_closeout])
        .to_options()
        .descr("Worktree management: plan — inspect merge/update state; gc — sweep-reap managed worktrees.")
        .command("worktree")
        .map(|c| c);

    let self_exit_check = self_exit_check_parser()
        .to_options()
        .descr("Layer 1 completion-scoped self-exit: one re-check that self-kills the calling task-scoped tmux session when its owned work is resolved AND `rally next` is non-actionable for a sustained streak. --persistent opts out.")
        .command("self-exit-check")
        .map(CliCommand::SelfExitCheck);

    // BACKLOG S-P3: rallyd store daemon lifecycle
    let daemon = daemon_parser()
        .to_options()
        .descr("Manage the per-repo rallyd store daemon: serve (foreground) | start (detached) | stop | status.")
        .command("daemon")
        .map(CliCommand::Daemon);

    construct!([
        init,
        setup,
        routes,
        hooks,
        enter,
        say,
        room,
        next,
        inbox,
        locate,
        replies,
        recent,
        check,
        hook,
        run,
        task_worker,
        sessions,
        inject,
        session_lifecycle,
        attach,
        capture,
        stop,
        retrospective,
        rotate,
        status,
        watch,
        migrate_legacy,
        doctor,
        version,
        backlog,
        board,
        risks,
        decisions,
        artifacts,
        claims,
        route_findings,
        check_ci,
        dag,
        wake_due,
        whoami,
        owners,
        mission,
        lead,
        ack,
        adopt,
        worktree,
        self_exit_check,
        daemon,
        claims_refresh,
        retract
    ])
    .to_options()
}

fn status_parser() -> impl Parser<StatusArgs> {
    // `rally status post --tool T --state <s> [--file P] [--intent I]
    //  [--blocked-ref ID] [--wake-after ISO] [--committed-sha SHA]
    //  [--worktree-branch BRANCH]`. For `done`, omitted git metadata is
    //  inferred from the current checkout when possible.
    let post_tool = string_arg("tool", "TOOL");
    let post_state = string_arg("state", "STATE");
    let post_file = optional_string_arg("file", "PATH");
    let post_intent = optional_string_arg("intent", "INTENT");
    let post_blocked_ref = optional_string_arg("blocked-ref", "EVENT_ID");
    let post_wake_after = optional_string_arg("wake-after", "ISO");
    let post_committed_sha = optional_string_arg("committed-sha", "SHA");
    let post_worktree_branch = optional_string_arg("worktree-branch", "BRANCH");
    let post_parser = construct!(
        post_tool,
        post_state,
        post_file,
        post_intent,
        post_blocked_ref,
        post_wake_after,
        post_committed_sha,
        post_worktree_branch
    )
    .map(
        |(tool, state, file, intent, blocked_ref, wake_after, committed_sha, worktree_branch)| {
            StatusPostArgs {
                tool,
                state,
                file,
                intent,
                blocked_ref,
                wake_after,
                committed_sha,
                worktree_branch,
            }
        },
    )
    .to_options()
    .descr("Append a typed agent-state heartbeat (idle|working|blocked|done).")
    .command("post")
    .map(StatusSubcommand::Post);

    // `rally status read [--tool T] [--active]`
    let read_tool = optional_string_arg("tool", "TOOL");
    let read_active = long("active")
        .help("Omit stale (>15m idle) entries and return stale_omitted count.")
        .switch();
    let read_parser = construct!(StatusReadArgs {
        tool(read_tool),
        active(read_active),
    })
    .to_options()
    .descr("Read the latest typed agent-state, projected per tool.")
    .command("read")
    .map(StatusSubcommand::Read);

    // `rally status --global` — existing multi-repo discovery aggregation,
    // preserved as a flag for back-compat.
    let global_parser = long("global")
        .switch()
        .guard(
            |on| *on,
            "rally status requires a subcommand (post|read) or --global",
        )
        .map(|_| StatusSubcommand::Global);

    let json = json_flag();
    let subcommand = construct!([post_parser, read_parser, global_parser]);
    construct!(json, subcommand).map(|(json, subcommand)| StatusArgs { json, subcommand })
}

fn init_parser() -> impl Parser<InitArgs> {
    let json = json_flag();
    let dry_run = dry_run_flag();
    let save_undo = long("save-undo").argument::<String>("FILE").optional();
    let undo = long("undo").argument::<String>("FILE").optional();
    construct!(InitArgs {
        json,
        dry_run,
        save_undo,
        undo
    })
}

fn hooks_parser() -> impl Parser<HooksArgs> {
    let status = bpaf::pure(HooksSubcommand::Status)
        .to_options()
        .descr("Show effective hook policy after env, repo, user, and default resolution.")
        .command("status");
    let reset = hooks_scope_parser()
        .map(|scope| HooksSubcommand::Reset(HooksSetArgs { scope }))
        .to_options()
        .descr("Clear enabled, prompt and room detail preferences for this scope.")
        .command("reset");
    let on = hooks_scope_parser()
        .map(|scope| HooksSubcommand::On(HooksSetArgs { scope }))
        .to_options()
        .descr("Enable automatic Rally hooks for the selected scope.")
        .command("on");
    let off = hooks_scope_parser()
        .map(|scope| HooksSubcommand::Off(HooksSetArgs { scope }))
        .to_options()
        .descr("Disable automatic Rally hooks for the selected scope.")
        .command("off");
    let prompt = construct!(hooks_scope_parser(), hooks_prompt_mode_parser())
        .map(|(scope, mode)| HooksSubcommand::Prompt(HooksPromptArgs { scope, mode }))
        .to_options()
        .descr("Set startup prompt mode: --once, --always, or --off.")
        .command("prompt");
    let room_detail = construct!(hooks_scope_parser(), hooks_room_detail_parser())
        .map(|(scope, detail)| HooksSubcommand::RoomDetail(HooksRoomDetailArgs { scope, detail }))
        .to_options()
        .descr("Set room-detail level: --brief or --verbose.")
        .command("room-detail");
    let json = json_flag();
    let subcommand = construct!([status, on, off, prompt, room_detail, reset]);
    construct!(json, subcommand).map(|(json, subcommand)| HooksArgs { json, subcommand })
}

fn rotate_parser() -> impl Parser<RotateArgs> {
    let json = json_flag();
    let days = optional_i64_arg("days", "N");
    let dry_run = dry_run_flag();
    construct!(RotateArgs {
        json,
        days,
        dry_run
    })
}

fn retrospective_parser() -> impl Parser<RetrospectiveArgs> {
    let json = json_flag();
    let out = optional_string_arg("out", "PATH");
    let engagement = optional_string_arg("engagement", "LABEL");
    construct!(RetrospectiveArgs {
        json,
        out,
        engagement
    })
}

fn enter_parser() -> impl Parser<EnterArgs> {
    let json = json_flag();
    let tool = string_arg("tool", "TOOL");
    let session_id = optional_string_arg("session-id", "SESSION_ID");
    let role = optional_string_arg("role", "ROLE");
    let paths = many_string_arg("path", "PATH");
    let since = optional_i64_arg("since", "SEQ");
    let engagement = optional_string_arg("engagement", "LABEL");
    let tier = optional_string_arg("tier", "TIER");
    construct!(EnterArgs {
        json,
        tool,
        session_id,
        role,
        paths,
        since,
        engagement,
        tier
    })
}

fn say_parser() -> impl Parser<SayArgs> {
    let json = json_flag();
    let tool = string_arg("tool", "TOOL");
    let subject = optional_string_arg("subject", "SUBJECT");
    let thread_id = optional_string_arg("thread-id", "THREAD_ID");
    let role = optional_string_arg("role", "ROLE");
    let summary = optional_string_arg("summary", "SUMMARY");
    let scopes = many_string_arg("scope", "SCOPE");
    let resources = many_string_arg("resource", "RESOURCE");
    let paths = many_string_arg("path", "PATH");
    let evidence = many_string_arg("evidence", "EVIDENCE");
    let target = target_arg();
    let target_policy = optional_string_arg("target-policy", "POLICY");
    let handoff_state = optional_string_arg("handoff-state", "STATE");
    let idempotency_key = optional_string_arg("idempotency-key", "KEY");
    let ref_id = optional_string_arg("ref", "EVENT_ID");
    let status = optional_string_arg("status", "STATUS");
    let severity = optional_string_arg("severity", "SEVERITY");
    let uri = optional_string_arg("uri", "URI");
    // B13: predictive contract markers (repeatable)
    let produces = many_string_arg("produces", "PATH_OR_SYMBOL");
    let depends = many_string_arg("depends", "PATH_OR_SYMBOL");
    // B1: lineage markers (all optional)
    let run_id = optional_string_arg("run", "RUN_ID");
    let step_id = optional_string_arg("step", "STEP_ID");
    // Repeatable: one DAG edge per (parent, step). `.many()` accepts zero/one/many,
    // so single- and zero-parent callers behave exactly as the prior optional form.
    let parent_step_ids = many_string_arg("parent-step", "STEP_ID");
    // B1: standby/wake specific args
    let reason = optional_string_arg("reason", "REASON");
    let wake_after = optional_string_arg("wake-after", "OFFSET_OR_ISO");
    let ref_standby = optional_string_arg("ref-standby", "EVENT_ID");
    let deliver = long("deliver")
        .help("handoff only: `inject` (default) records the handoff AND injects it into the target's live rally-managed pane; falls back to record-only (with a reported reason) when the target is not a live managed session or inject is refused. `record` resolves the recipient room without injection. `local` records in this room without a pane lookup or injection.")
        .argument::<String>("MODE")
        .optional();
    let audit_only = long("audit-only")
        .help("Record a targeted external handoff for local audit only. No inbox item, wake or ACK deadline.")
        .switch();
    let ack_within = long("ack-within")
        .help("New named handoffs default to a 5m ACK deadline. Override with 90s, 10m or 2h. After it passes with no receiver ack, the sender's `rally next` records one `risk` fact (no-response) and lists the handoff under overdue_handoffs until the receiver acks.")
        .argument::<String>("DURATION")
        .optional();
    let bins = backend_bins_parser();
    // KIND is a closed set, so `--help` has to name it. Discovering the set by
    // trial costs a junk fact in a live room per guess.
    let kind_help = format!(
        "fact kind to post; one of: {}",
        FactKind::say_kinds_display()
    );
    let kind = positional::<String>("KIND")
        .help(kind_help.as_str())
        .parse(parse_fact_kind);
    construct!(
        json,
        tool,
        subject,
        thread_id,
        role,
        summary,
        scopes,
        resources,
        paths,
        evidence,
        target,
        target_policy,
        handoff_state,
        idempotency_key,
        ref_id,
        status,
        severity,
        uri,
        produces,
        depends,
        run_id,
        step_id,
        parent_step_ids,
        reason,
        wake_after,
        ref_standby,
        deliver,
        audit_only,
        ack_within,
        bins,
        kind
    )
    .map(
        |(
            json,
            tool,
            subject,
            thread_id,
            role,
            summary,
            scopes,
            resources,
            paths,
            evidence,
            target,
            target_policy,
            handoff_state,
            idempotency_key,
            ref_id,
            status,
            severity,
            uri,
            produces,
            depends,
            run_id,
            step_id,
            parent_step_ids,
            reason,
            wake_after,
            ref_standby,
            deliver,
            audit_only,
            ack_within,
            bins,
            kind,
        )| SayArgs {
            json,
            kind,
            tool,
            subject,
            thread_id,
            role,
            summary,
            scopes,
            resources,
            paths,
            evidence,
            target,
            target_policy,
            handoff_state,
            idempotency_key,
            ref_id,
            status,
            severity,
            uri,
            produces,
            depends,
            run_id,
            step_id,
            parent_step_ids,
            reason,
            wake_after,
            ref_standby,
            deliver,
            audit_only,
            ack_within,
            bins,
        },
    )
}

fn room_parser() -> impl Parser<RoomArgs> {
    let compact = long("compact").help("bounded advisory agent view; requires --tool; --since marks changes without hiding active obligations").switch();
    let json = json_flag();
    let tool = optional_string_arg("tool", "TOOL");
    let role = optional_string_arg("role", "ROLE");
    let paths = many_string_arg("path", "PATH");
    let event_id = optional_string_arg("event", "EVENT_ID");
    let thread_id = optional_string_arg("thread", "THREAD_ID");
    let since = optional_i64_arg("since", "SEQ");
    let readers = long("readers")
        .help("R10: project per-tool read receipts from ledger read-checkpoint facts")
        .switch();
    let include_archived = long("include-archived")
        .help(
            "re-include every recency-decayed fact and every stale presence row; disables the configured default ceiling. \
             An explicit --budget-bytes still applies and reports overflow rather than cutting \
             archived facts",
        )
        .switch();
    let budget_bytes = long("budget-bytes")
        .help(
            "byte ceiling for the complete response; 0 disables it. Overrides the configured \
             room_budget_fraction x consumer_context_bytes, including with --include-archived.",
        )
        .argument::<usize>("BYTES")
        .optional();
    let actionable = long("actionable")
        .help("show current action-bearing work and fresh/participating actors; raw history is unchanged")
        .switch();
    construct!(RoomArgs {
        compact,
        json,
        tool,
        role,
        paths,
        event_id,
        thread_id,
        since,
        readers,
        include_archived,
        budget_bytes,
        actionable
    })
}

fn next_parser() -> impl Parser<NextArgs> {
    let json = json_flag();
    let audit = long("audit")
        .help("observation-only: rank work without writing presence, wake, or read facts")
        .switch();
    let tool = string_arg("tool", "TOOL");
    let role = optional_string_arg("role", "ROLE");
    let paths = many_string_arg("path", "PATH");
    let limit = bounded_i64_arg("limit", "N", 5, 1, 20);
    construct!(NextArgs {
        json,
        audit,
        tool,
        role,
        paths,
        limit
    })
}

fn inbox_parser() -> impl Parser<InboxArgs> {
    let json = json_flag();
    let tools = long("tool")
        .help("tool id whose inbox to read; repeat to read several in one call")
        .argument::<String>("TOOL")
        .some("--tool is required");
    let limit = bounded_i64_arg(
        "limit",
        "N",
        20,
        1,
        crate::store::MAX_CALLER_PAGE_ROWS as i64,
    );
    let before = long("before")
        .help("read addressed rows with sequence below this page cursor")
        .argument::<i64>("SEQ")
        .optional();
    let global = long("global")
        .help("Show references from registered projects")
        .switch();
    let expected_projects = long("expect-project")
        .help("Require a registered project in the global result. Repeat for each expected room")
        .argument::<String>("NAME")
        .many();
    construct!(InboxArgs {
        global,
        expected_projects,
        json,
        tools,
        limit,
        before
    })
}

fn retract_parser() -> impl Parser<RetractArgs> {
    let json = json_flag();
    let tool = string_arg("tool", "TOOL");
    let reason = long("reason")
        .help("why the fact is withdrawn (required; recorded verbatim)")
        .argument::<String>("WHY");
    let superseded_by = long("superseded-by")
        .help("event id of the corrected fact that replaces the withdrawn one")
        .argument::<String>("FACT_ID")
        .optional();
    let fact_id = positional::<String>("FACT_ID");
    construct!(json, tool, reason, superseded_by, fact_id).map(
        |(json, tool, reason, superseded_by, fact_id)| RetractArgs {
            json,
            fact_id,
            tool,
            reason,
            superseded_by,
        },
    )
}

fn locate_parser() -> impl Parser<LocateArgs> {
    let json = json_flag();
    let event_id = positional::<String>("EVENT_ID");
    construct!(json, event_id).map(|(json, event_id)| LocateArgs { json, event_id })
}

fn replies_parser() -> impl Parser<RepliesArgs> {
    let json = json_flag();
    let event_ids = long("ref")
        .argument::<String>("EVENT_ID")
        .guard(|id| !id.trim().is_empty(), "--ref must not be blank")
        .some("at least one --ref is required");
    let progress_within = long("progress-within")
        .help("Warn on silence after a receiver response, e.g. 10m. Never retries work.")
        .argument::<String>("DURATION")
        .optional();
    construct!(RepliesArgs {
        json,
        event_ids,
        progress_within
    })
}

fn recent_parser() -> impl Parser<RecentArgs> {
    let json = json_flag();
    let all = long("all").switch();
    let limit = bounded_i64_arg("limit", "N", 20, 1, 500);
    let include_archived = long("include-archived")
        .help("re-include recency-decayed (archived) facts in the recent listing")
        .switch();
    let kinds = long("kind")
        .help("keep only this kind (repeatable or comma-separated, e.g. handoff,artifact)")
        .argument::<String>("KIND")
        .many();
    let tool = long("tool")
        .help("keep only facts authored by this tool id")
        .argument::<String>("TOOL")
        .optional();
    let target = long("target")
        .help("keep only facts addressed to this target")
        .argument::<String>("TARGET")
        .optional();
    let since = long("since")
        .help("newer than: RFC 3339 time or an age like 30m, 2h, 7d")
        .argument::<String>("WHEN")
        .optional();
    let until = long("until")
        .help("older than: RFC 3339 time or an age like 30m, 2h, 7d")
        .argument::<String>("WHEN")
        .optional();
    let include_bookkeeping = long("include-bookkeeping")
        .help("include presence, read-cursor and claim-renewal rows (hidden by default)")
        .switch();
    construct!(RecentArgs {
        json,
        all,
        limit,
        include_archived,
        kinds,
        tool,
        target,
        since,
        until,
        include_bookkeeping
    })
}

fn migrate_legacy_parser() -> impl Parser<MigrateLegacyArgs> {
    let json = json_flag();
    construct!(MigrateLegacyArgs { json })
}

fn doctor_parser() -> impl Parser<DoctorArgs> {
    let json = json_flag();
    let orphan_claim = long("orphan-claim")
        .help("Recover one exited local-process claim by exact id; preview unless --apply is given")
        .argument::<String>("ID")
        .optional();
    let migrate_db_only = long("migrate-db-only")
        .help("Inspect DB-only history; add --apply to install one canonical segment offline")
        .switch();
    let engagement = optional_string_arg("engagement", "LABEL");
    let canonical_paths = long("canonical-paths")
        .help("Report non-canonical scopes and suffix collisions in active claims")
        .switch();
    let prune_rooms = long("prune-rooms")
        .help("Classify rooms registry entries as live/stale (dry-run by default)")
        .switch();
    let reap_stale = long("reap-stale")
        .help("Reap stale in-room state; --claim-id selects one active claim with an expired lease")
        .switch();
    let claim_id = optional_string_arg("claim-id", "ID");
    let apply = long("apply")
        .help("Commit the change: rewrite the registry index for --prune-rooms, commit --reap-stale writes, archive --sweep-corrupt snapshots, write --repair-ledger renumbering")
        .switch();
    let sweep_corrupt = long("sweep-corrupt")
        .help("Move quarantined facts.db.corrupt.* snapshots into .rally/archive/swept/ (dry-run by default; never deletes)")
        .switch();
    let ledger_health = long("ledger-health")
        .help("Report JSONL ledger health without opening the store (default when no mode is given; works on a store too corrupt to open)")
        .switch();
    let repair_ledger = long("repair-ledger")
        .help("Renumber ledger rows to unique increasing seqs (dry-run by default; archives originals before writing)")
        .switch();
    let keep = optional_i64_arg("keep", "N");
    let max_age_days = optional_i64_arg("max-age-days", "N");
    let compact_log = long("compact-log")
        .help("Render a diagnostic log with presence/heartbeat runs collapsed into counts (read-only)")
        .switch();
    let log_file = optional_string_arg("log-file", "PATH");
    let binary_skew = long("binary-skew")
        .help("Compare the running binary's build stamp against this checkout's HEAD (read-only)")
        .switch();
    let schema_floor = long("schema-floor")
        .help("Report the room's recorded event-kind schema floor; raise it to this binary's generation with --apply (do that only once every binary in the room is upgraded)")
        .switch();
    construct!(DoctorArgs {
        json,
        orphan_claim,
        migrate_db_only,
        engagement,
        canonical_paths,
        prune_rooms,
        reap_stale,
        claim_id,
        apply,
        sweep_corrupt,
        ledger_health,
        repair_ledger,
        keep,
        max_age_days,
        compact_log,
        log_file,
        binary_skew,
        schema_floor
    })
}

fn claims_refresh_parser() -> impl Parser<ClaimsRefreshArgs> {
    let json = json_flag();
    let tool = string_arg("tool", "TOOL");
    let lane = string_arg("lane", "LANE");
    let manifest = string_arg("manifest", "PATH");
    construct!(ClaimsRefreshArgs {
        json,
        tool,
        lane,
        manifest
    })
}

fn check_parser() -> impl Parser<CheckArgs> {
    let json = json_flag();
    let tool = optional_string_arg("tool", "TOOL");
    let actor = optional_string_arg("actor", "ACTOR");
    let path = optional_string_arg("path", "PATH");
    let strict = long("strict").switch();
    // #9 tier-fit advisory args (ignored for non-tier-fit phases)
    let role = optional_string_arg("role", "ROLE");
    let proposed_tier = optional_string_arg("proposed-tier", "TIER");
    let enforce = long("enforce")
        .help("liveness: release conflicted-out squads' claims + alert (never blocks).")
        .switch();
    let changed = many_string_arg("changed", "PATH");
    let phase = positional::<String>("PHASE")
        .optional()
        .map(|phase| phase.unwrap_or_else(|| "before-write".to_string()));
    construct!(
        json,
        tool,
        actor,
        path,
        strict,
        role,
        proposed_tier,
        enforce,
        changed,
        phase
    )
    .map(
        |(json, tool, actor, path, strict, role, proposed_tier, enforce, changed, phase)| {
            CheckArgs {
                json,
                phase,
                tool,
                actor,
                path,
                strict,
                role,
                proposed_tier,
                enforce,
                changed,
            }
        },
    )
}

fn hook_parser() -> impl Parser<HookArgs> {
    let tool = string_arg("tool", "TOOL");
    let session_id = optional_string_arg("session-id", "SESSION_ID");
    let repo_root = optional_string_arg("repo-root", "DIR").map(|value| value.map(Into::into));
    let strict = long("strict")
        .help("Emit the host blocking response for stop-severity findings.")
        .switch();
    let before_write = construct!(tool, session_id, repo_root, strict)
        .map(
            |(tool, session_id, repo_root, strict)| HookBeforeWriteArgs {
                tool,
                session_id,
                repo_root,
                strict,
            },
        )
        .to_options()
        .descr("Run the whole before-write coordination transaction and emit the host envelope.")
        .command("before-write")
        .map(HookSubcommand::BeforeWrite);
    let capabilities = bpaf::pure(HookSubcommand::Capabilities)
        .to_options()
        .descr("Report the hook contract version, served phases, and effect tables.")
        .command("capabilities");
    let json = json_flag();
    let subcommand = construct!([before_write, capabilities]);
    construct!(json, subcommand).map(|(json, subcommand)| HookArgs { json, subcommand })
}

fn run_parser() -> impl Parser<RunArgs> {
    let command_json = long("command-json")
        .help("Interactive custom host argv as JSON.")
        .argument::<String>("ARGV_JSON")
        .optional();
    let json = json_flag();
    let dry_run = dry_run_flag();
    let name = optional_string_arg("name", "NAME");
    // Parse the raw string once, then derive the typed Backend from it, so the
    // raw `"auto"` distinction survives for the live-socket preference.
    let backend = string_arg("backend", "BACKEND")
        .fallback("auto".to_string())
        .parse(|raw| Backend::parse(&raw).map(|backend| (backend, raw)));
    let session_id = optional_string_arg("session-id", "SESSION_ID");
    let tool = optional_string_arg("tool", "TOOL");
    let model = long("model")
        .help("Model ID or alias. Required for Ollama.")
        .argument::<String>("ID")
        .optional();
    let task = long("task")
        .help("Run one prompt and exit.")
        .argument::<String>("PROMPT")
        .optional();
    let resources = many_string_arg("resource", "RESOURCE");
    let bins = backend_bins_parser();
    let agent = positional::<String>("AGENT");
    // Two spellings, both meaning "opt out of per-agent worktree provisioning".
    // Either flag yields `shared = true`; default = false (isolated).
    let shared = long("shared").switch();
    let no_worktree = long("no-worktree").switch();
    let shared = construct!(shared, no_worktree).map(|(a, b)| a || b);
    construct!(
        json,
        dry_run,
        name,
        backend,
        session_id,
        tool,
        model,
        task,
        resources,
        bins,
        shared,
        command_json,
        agent
    )
    .map(
        |(
            json,
            dry_run,
            name,
            (backend, backend_raw),
            session_id,
            tool,
            model,
            task,
            resources,
            bins,
            shared,
            command_json,
            agent,
        )| {
            RunArgs {
                command_json,
                json,
                dry_run,
                agent,
                name,
                backend,
                backend_raw,
                session_id,
                tool,
                model,
                task,
                resources,
                bins,
                shared,
            }
        },
    )
}

fn task_worker_parser() -> impl Parser<TaskWorkerArgs> {
    let session_id = string_arg("session-id", "SESSION_ID");
    construct!(TaskWorkerArgs { session_id })
}

fn sessions_parser() -> impl Parser<SessionsArgs> {
    let json = json_flag();
    let reap = long("reap")
        .help("Tombstone sessions projected as stale. Unknown sessions are left untouched.")
        .switch();
    let reap_processes = long("reap-processes")
        .help(
            "Also reap orphan agent OS processes (codex mcp-server, node codex mcp-server, \
             post-turn-zombie). Dry-run unless --apply.",
        )
        .switch();
    let apply = long("apply")
        .help(
            "Actually kill staged processes (TERM then KILL). \
             Default = dry-run, list only. Only meaningful with --reap-processes.",
        )
        .switch();
    let bins = backend_bins_parser();
    construct!(SessionsArgs {
        json,
        reap,
        reap_processes,
        apply,
        bins
    })
}

fn owners_parser() -> impl Parser<OwnersArgs> {
    let json = json_flag();
    let dirty = long("dirty")
        .help("Map current git dirty paths to active claims and owner/session liveness")
        .switch();
    let bins = backend_bins_parser();
    construct!(OwnersArgs { json, dirty, bins })
}

fn inject_parser() -> impl Parser<InjectArgs> {
    let json = json_flag();
    let dry_run = dry_run_flag();
    let text = optional_string_arg("text", "TEXT");
    let handoff = handoff_arg();
    let require_ack = long("require-ack")
        .long("wait-ack")
        .help("Wait for the target's acknowledgment; handoffs return pending by default")
        .switch();
    let timeout_seconds = bounded_i64_arg("timeout-seconds", "SECONDS", 10, 1, 600);
    let bins = backend_bins_parser();
    let tool = optional_string_arg("tool", "TOOL")
        .map(|value| value.unwrap_or_else(|| "unknown".to_string()));
    let intent = string_arg("intent", "INTENT")
        .parse(|value| match value.as_str() {
            "inform" => Ok(MessageIntent::Inform),
            "request" => Ok(MessageIntent::Request),
            "propose" => Ok(MessageIntent::Propose),
            "directive" => Ok(MessageIntent::Directive),
            _ => Err(RallyError::Usage(format!(
                "--intent must be inform, request, propose, or directive; got {value}"
            ))),
        })
        .fallback(MessageIntent::Directive);
    let responsibility = string_arg("responsibility", "RESPONSIBILITY")
        .parse(|value| match value.as_str() {
            "investigator" => Ok(WorkResponsibility::Investigator),
            "planner" => Ok(WorkResponsibility::Planner),
            "implementer" => Ok(WorkResponsibility::Implementer),
            "verifier" => Ok(WorkResponsibility::Verifier),
            "reviewer" => Ok(WorkResponsibility::Reviewer),
            "integrator" => Ok(WorkResponsibility::Integrator),
            "operator" => Ok(WorkResponsibility::Operator),
            "unspecified" => Ok(WorkResponsibility::Unspecified),
            _ => Err(RallyError::Usage(format!(
                "--responsibility must be investigator, planner, implementer, verifier, reviewer, integrator, operator, or unspecified; got {value}"
            ))),
        })
        .fallback(WorkResponsibility::Unspecified);
    // Plan F sync override. Restricted by the daemon to Stop|Retraction
    // semantics — see InjectArgs::urgent docstring + F plan §sync override.
    let urgent = long("urgent")
        .help("Plan F sync override: daemon writes the directive synchronously to the PTY. Only honored for Stop|Retraction; the daemon REJECTS urgent on Deliver+Addition/Revision to protect TUI integrity.")
        .switch();
    let retry_wake = optional_string_arg("retry-wake", "WAKE_ID");
    let target = positional::<String>("TARGET");
    construct!(
        json,
        dry_run,
        text,
        handoff,
        require_ack,
        timeout_seconds,
        bins,
        tool,
        intent,
        responsibility,
        urgent,
        retry_wake,
        target
    )
    .map(
        |(
            json,
            dry_run,
            text,
            handoff,
            require_ack,
            timeout_seconds,
            bins,
            tool,
            intent,
            responsibility,
            urgent,
            retry_wake,
            target,
        )| {
            InjectArgs {
                json,
                dry_run,
                target,
                text,
                handoff,
                require_ack,
                timeout_seconds,
                bins,
                tool,
                intent,
                responsibility,
                urgent,
                retry_wake,
            }
        },
    )
}

fn session_lifecycle_parser() -> impl Parser<SessionLifecycleArgs> {
    let ensure_tool = string_arg("tool", "TOOL");
    let ensure_session_id = optional_string_arg("session-id", "SESSION_ID");
    let adapter = optional_string_arg("adapter", "HOST");
    let strict = long("strict")
        .help("Report blocking as enforced only when the active host contract can deny.")
        .switch();
    let native_hook = long("native-hook")
        .help("Attest that the host invokes Rally's native before-write transaction.")
        .switch();
    let lifecycle_close = long("lifecycle-close")
        .help("Attest that the host invokes `rally session close` on real session exit.")
        .switch();
    let live_delivery = long("live-delivery")
        .help("Attest that this session has a receipt-capable live delivery path.")
        .switch();
    let resources = many_string_arg("resource", "RESOURCE");
    let ensure = construct!(
        ensure_tool,
        ensure_session_id,
        adapter,
        strict,
        native_hook,
        lifecycle_close,
        live_delivery,
        resources
    )
    .map(
        |(
            tool,
            session_id,
            adapter,
            strict,
            native_hook,
            lifecycle_close,
            live_delivery,
            resources,
        )| SessionLifecycleSubcommand::Ensure(SessionEnsureArgs {
            tool,
            session_id,
            adapter,
            strict,
            native_hook,
            lifecycle_close,
            live_delivery,
            resources,
        }),
    )
    .to_options()
    .descr("Mint a fresh lease unless --session-id/RALLY_SESSION_ID already supplies the parent lease; append exact-session presence and capability evidence.")
    .command("ensure");

    let close_tool = string_arg("tool", "TOOL");
    let close_session_id = optional_string_arg("session-id", "SESSION_ID");
    let close = construct!(close_tool, close_session_id)
        .map(|(tool, session_id)| {
            SessionLifecycleSubcommand::Close(SessionCloseArgs { tool, session_id })
        })
        .to_options()
        .descr("Close the exact parent lease and release only claims authored by that tool/session pair.")
        .command("close");

    let current_tool = optional_string_arg("tool", "TOOL");
    let current = construct!(current_tool)
        .map(|tool| SessionLifecycleSubcommand::Current(SessionCurrentArgs { tool }))
        .to_options()
        .descr("Read the bounded current lease projection, including explicit freshness and omission counts.")
        .command("current");

    let history_tool = optional_string_arg("tool", "TOOL");
    let history_limit = bounded_i64_arg("limit", "N", 20, 1, 100);
    let history = construct!(history_tool, history_limit)
        .map(|(tool, limit)| {
            SessionLifecycleSubcommand::History(SessionHistoryArgs { tool, limit })
        })
        .to_options()
        .descr("Read recent explicit lease transitions without expanding the current view.")
        .command("history");

    let json = json_flag();
    let subcommand = construct!([ensure, close, current, history]);
    construct!(json, subcommand).map(|(json, subcommand)| SessionLifecycleArgs { json, subcommand })
}

fn session_action_parser(action: SessionAction) -> impl Parser<SessionActionArgs> {
    let json = json_flag();
    let dry_run = dry_run_flag();
    let lines = bounded_i64_arg("lines", "N", 120, 1, 2000);
    let bins = backend_bins_parser();
    let target = positional::<String>("TARGET");
    construct!(json, dry_run, lines, bins, target).map(
        move |(json, dry_run, lines, bins, target)| SessionActionArgs {
            json,
            dry_run,
            action,
            target,
            lines,
            bins,
        },
    )
}

fn watch_parser() -> impl Parser<WatchArgs> {
    let retry_targets = string_arg("retry-target", "TOOL").many();
    let tool = optional_string_arg("tool", "TOOL");
    let interval = string_arg("interval", "SECS")
        .parse(|v| parse_i64_arg("interval", v))
        .parse(|v| {
            if v > 0 {
                Ok(v as u64)
            } else {
                Err(RallyError::Usage("--interval must be > 0".to_string()))
            }
        })
        .fallback(5u64);
    let max_interval = string_arg("max-interval", "SECS")
        .parse(|v| parse_i64_arg("max-interval", v))
        .parse(|v| {
            if v > 0 {
                Ok(v as u64)
            } else {
                Err(RallyError::Usage("--max-interval must be > 0".to_string()))
            }
        })
        .fallback(300u64);
    let on_activity = optional_string_arg("on-activity", "CMD");
    let once = long("once").switch();
    let duration_hours = string_arg("duration-hours", "HOURS")
        .parse(|v| {
            v.parse::<f64>()
                .map_err(|_| RallyError::Usage(format!("invalid --duration-hours value {v}")))
        })
        .optional();
    let json = json_flag();
    let print_launchd = long("print-launchd").switch();
    let print_systemd = long("print-systemd").switch();
    let inbox = long("inbox")
        .help("Stream the addressed inbox page for --tool in JSON mode")
        .switch();
    let poll = long("poll").switch();
    let ack_file = optional_string_arg("ack-file", "PATH");
    construct!(
        tool,
        interval,
        max_interval,
        on_activity,
        once,
        duration_hours,
        json,
        print_launchd,
        print_systemd,
        poll,
        inbox,
        retry_targets,
        ack_file
    )
    .map(
        |(
            tool,
            interval,
            max_interval,
            on_activity,
            once,
            duration_hours,
            json,
            print_launchd,
            print_systemd,
            poll,
            inbox,
            retry_targets,
            ack_file,
        )| WatchArgs {
            tool,
            interval,
            max_interval,
            on_activity,
            once,
            duration_hours,
            json,
            print_launchd,
            print_systemd,
            poll,
            inbox,
            retry_targets,
            ack_file,
        },
    )
}

fn backend_bins_parser() -> impl Parser<BackendBins> {
    // PROVENANCE: previously also parsed `--herdr-bin <PATH>` and `--herdr-socket <PATH>`
    // for `Backend::Herdr`. Both flags were ignored at runtime once Plan F retired the
    // herdr lane (BackendRunner discarded the fields). They are now removed from the
    // CLI surface entirely so `rally inject --help` no longer advertises a no-op flag.
    let tmux_bin = optional_string_arg("tmux-bin", "PATH")
        .map(|value| value.unwrap_or_else(|| "tmux".to_string()));
    let cmux_bin = optional_string_arg("cmux-bin", "PATH")
        .map(|value| value.unwrap_or_else(|| "cmux".to_string()));
    construct!(BackendBins { tmux_bin, cmux_bin })
}

fn json_flag() -> impl Parser<bool> {
    long("json").switch()
}

fn dry_run_flag() -> impl Parser<bool> {
    long("dry-run").switch()
}

fn string_arg(name: &'static str, metavar: &'static str) -> impl Parser<String> {
    long(name).argument::<String>(metavar)
}

fn optional_string_arg(name: &'static str, metavar: &'static str) -> impl Parser<Option<String>> {
    string_arg(name, metavar).optional()
}

fn many_string_arg(name: &'static str, metavar: &'static str) -> impl Parser<Vec<String>> {
    string_arg(name, metavar).many()
}

fn optional_i64_arg(name: &'static str, metavar: &'static str) -> impl Parser<Option<i64>> {
    string_arg(name, metavar)
        .parse(move |value| parse_i64_arg(name, value))
        .optional()
}

fn bounded_i64_arg(
    name: &'static str,
    metavar: &'static str,
    default: i64,
    min: i64,
    max: i64,
) -> impl Parser<i64> {
    string_arg(name, metavar)
        .parse(move |value| parse_i64_arg(name, value))
        .parse(move |value| {
            if (min..=max).contains(&value) {
                Ok(value)
            } else {
                Err(RallyError::Usage(format!(
                    "--{name} must be between {min} and {max}, got {value}"
                )))
            }
        })
        .fallback(default)
}

fn target_arg() -> impl Parser<Option<String>> {
    let target = optional_string_arg("target", "TOOL");
    let to = optional_string_arg("to", "TOOL");
    construct!(target, to).parse(|(target, to)| match (target, to) {
        (Some(_), Some(_)) => Err(RallyError::Usage(
            "cannot use --target and --to together".to_string(),
        )),
        (target, to) => Ok(target.or(to)),
    })
}

fn handoff_arg() -> impl Parser<Option<String>> {
    let handoff = optional_string_arg("handoff", "EVENT_ID");
    let ref_id = optional_string_arg("ref", "EVENT_ID");
    construct!(handoff, ref_id).parse(|(handoff, ref_id)| match (handoff, ref_id) {
        (Some(_), Some(_)) => Err(RallyError::Usage(
            "cannot use --handoff and --ref together".to_string(),
        )),
        (handoff, ref_id) => Ok(handoff.or(ref_id)),
    })
}

fn parse_fact_kind(value: String) -> Result<FactKind> {
    FactKind::parse(&value).ok_or_else(|| {
        // Name the valid set, not just the bad token: an error that only says
        // what failed leaves the caller guessing, and each guess is a fact
        // written to a live room.
        RallyError::Usage(format!(
            "unsupported fact kind {value}; valid kinds: {}",
            FactKind::say_kinds_display()
        ))
    })
}

fn parse_i64_arg(name: &str, value: String) -> Result<i64> {
    value
        .parse::<i64>()
        .map_err(|_| RallyError::Usage(format!("invalid --{name} value {value}")))
}

fn version_parser() -> impl Parser<VersionArgs> {
    let json = json_flag();
    construct!(VersionArgs { json })
}

fn hooks_scope_parser() -> impl Parser<HooksScopeArg> {
    optional_string_arg("scope", "repo|user")
        .map(|scope| scope.unwrap_or_else(|| "repo".to_string()))
        .parse(|value| match value.trim().to_ascii_lowercase().as_str() {
            "repo" => Ok(HooksScopeArg::Repo),
            "user" => Ok(HooksScopeArg::User),
            _ => Err(RallyError::Usage(format!(
                "--scope must be repo or user, got {value:?}"
            ))),
        })
}

fn hooks_prompt_mode_parser() -> impl Parser<HooksPromptModeArg> {
    let once = long("once").switch();
    let always = long("always").switch();
    let off = long("off").switch();
    construct!(once, always, off).parse(|(once, always, off)| {
        let selected = [once, always, off]
            .into_iter()
            .filter(|value| *value)
            .count();
        match (selected, once, always, off) {
            (1, true, false, false) => Ok(HooksPromptModeArg::Once),
            (1, false, true, false) => Ok(HooksPromptModeArg::Always),
            (1, false, false, true) => Ok(HooksPromptModeArg::Off),
            (0, _, _, _) => Err(RallyError::Usage(
                "rally hooks prompt requires one of --once, --always, or --off".to_string(),
            )),
            _ => Err(RallyError::Usage(
                "rally hooks prompt accepts only one of --once, --always, or --off".to_string(),
            )),
        }
    })
}

fn hooks_room_detail_parser() -> impl Parser<HooksRoomDetailArg> {
    let brief = long("brief").switch();
    let verbose = long("verbose").switch();
    construct!(brief, verbose).parse(|(brief, verbose)| {
        let selected = [brief, verbose].into_iter().filter(|value| *value).count();
        match (selected, brief, verbose) {
            (1, true, false) => Ok(HooksRoomDetailArg::Brief),
            (1, false, true) => Ok(HooksRoomDetailArg::Verbose),
            (0, _, _) => Err(RallyError::Usage(
                "rally hooks room-detail requires one of --brief or --verbose".to_string(),
            )),
            _ => Err(RallyError::Usage(
                "rally hooks room-detail accepts only one of --brief or --verbose".to_string(),
            )),
        }
    })
}

fn whoami_parser() -> impl Parser<WhoamiArgs> {
    let json = json_flag();
    let tool = optional_string_arg("tool", "TOOL");
    construct!(WhoamiArgs { json, tool })
}

// ─── Work surface parsers (appended) ─────────────────────────────────────────

fn backlog_parser() -> impl Parser<BacklogArgs> {
    // `rally backlog add --tool .. --id .. --intent .. [--target ..] [--expected-by ..] [--status ..] [--owns ..] [--depends-on ..]`
    let tool = string_arg("tool", "TOOL");
    let id = string_arg("id", "ID");
    let intent = string_arg("intent", "INTENT");
    let owns = many_string_arg("owns", "PATH");
    let depends_on = many_string_arg("depends-on", "ID");
    let status = optional_string_arg("status", "STATUS");
    let target = optional_string_arg("target", "TOOL");
    let expected_by = optional_string_arg("expected-by", "WHEN");
    let add_parser = construct!(
        tool,
        id,
        intent,
        owns,
        depends_on,
        status,
        target,
        expected_by
    )
    .map(
        |(tool, id, intent, owns, depends_on, status, target, expected_by)| BacklogAddArgs {
            tool,
            id,
            intent,
            owns,
            depends_on,
            status,
            target,
            expected_by,
        },
    )
    .to_options()
    .descr("Add a new backlog item to the room ledger.")
    .command("add")
    .map(BacklogSubcommand::Add);

    // `rally backlog update --tool .. --id .. [--status ..] [--expected-by ..] ...`
    let update_tool = string_arg("tool", "TOOL");
    let update_id = string_arg("id", "ID");
    let update_intent = optional_string_arg("intent", "INTENT");
    let update_owns = many_string_arg("owns", "PATH");
    let update_depends_on = many_string_arg("depends-on", "ID");
    let update_status = optional_string_arg("status", "STATUS");
    let update_target = optional_string_arg("target", "TOOL");
    let update_expected_by = optional_string_arg("expected-by", "WHEN");
    let update_parser = construct!(
        update_tool,
        update_id,
        update_intent,
        update_owns,
        update_depends_on,
        update_status,
        update_target,
        update_expected_by
    )
    .map(
        |(tool, id, intent, owns, depends_on, status, target, expected_by)| BacklogUpdateArgs {
            tool,
            id,
            intent,
            owns,
            depends_on,
            status,
            target,
            expected_by,
        },
    )
    .to_options()
    .descr("Update a backlog item's plan/status while preserving omitted fields.")
    .command("update")
    .map(BacklogSubcommand::Update);

    // `rally backlog list [--json]`
    let list_parser = bpaf::pure(())
        .to_options()
        .descr("List open backlog items.")
        .command("list")
        .map(|_| BacklogSubcommand::List);

    // `rally backlog done --tool .. --id ..`
    let done_tool = string_arg("tool", "TOOL");
    let done_id = string_arg("id", "ID");
    let done_parser = construct!(done_tool, done_id)
        .map(|(tool, id)| BacklogDoneArgs { tool, id })
        .to_options()
        .descr("Mark a backlog item done (closes it; drops out of `list`).")
        .command("done")
        .map(BacklogSubcommand::Done);

    let json = json_flag();
    let subcommand = construct!([add_parser, list_parser, update_parser, done_parser]);
    construct!(json, subcommand).map(|(json, subcommand)| BacklogArgs { json, subcommand })
}

fn ack_parser() -> impl Parser<AckArgs> {
    let json = json_flag();
    let tool = string_arg("tool", "TOOL");
    construct!(AckArgs { json, tool })
}

/// Layer 1 parser: `rally self-exit-check --tool <self> [--persistent]
/// [--required-streak N]`.
fn self_exit_check_parser() -> impl Parser<SelfExitCheckArgs> {
    let json = json_flag();
    let tool = string_arg("tool", "TOOL");
    let persistent = long("persistent")
        .help("Opt out: a deliberately-persistent session never self-exits on the implicit completion path.")
        .switch();
    let required_streak = optional_i64_arg("required-streak", "N");
    construct!(SelfExitCheckArgs {
        json,
        tool,
        persistent,
        required_streak
    })
}

/// C-FLEET: parser for `rally adopt <name> [--tmux …|--cmux …] [--tool …]
/// [--agent …] [--backend …]`. Mutual exclusion between `--tmux` and `--cmux`
/// is validated inside `command_adopt`. HERDR-INDEPENDENT: no `--pane` arm.
fn adopt_parser() -> impl Parser<AdoptArgs> {
    let json = json_flag();
    let tmux = optional_string_arg("tmux", "TARGET");
    let cmux = optional_string_arg("cmux", "TARGET");
    let tool = optional_string_arg("tool", "TOOL");
    let agent = optional_string_arg("agent", "AGENT");
    let backend = long("backend")
        .help("Backend hint (tmux|cmux). Auto-inferred from --tmux/--cmux when omitted.")
        .argument::<String>("BACKEND")
        .optional()
        .parse(|opt| match opt {
            None => Ok(None),
            Some(s) => Backend::parse(&s).map(Some),
        });
    // Positional MUST be the rightmost item per bpaf convention.
    let name = positional::<String>("NAME");
    construct!(json, tmux, cmux, tool, agent, backend, name).map(
        |(json, tmux, cmux, tool, agent, backend, name)| AdoptArgs {
            json,
            name,
            tmux,
            cmux,
            tool,
            agent,
            backend,
        },
    )
}

fn lead_parser() -> impl Parser<LeadArgs> {
    let show = bpaf::pure(())
        .to_options()
        .descr("Show the current lead, its tier, and how it was assigned.")
        .command("show")
        .map(|_| LeadSubcommand::Show);
    let h_tool = string_arg("tool", "TOOL");
    let h_to = string_arg("to", "TOOL");
    let h_force = long("force")
        .help("Take the seat from a live incumbent, recorded as a seizure (not a credential).")
        .switch();
    let handoff = construct!(h_tool, h_to, h_force)
        .map(|(tool, to, force)| LeadTargetArgs {
            tool,
            to,
            user_designated: false,
            force,
        })
        .to_options()
        .descr("Hand the lead title to another (frontier) agent.")
        .command("handoff")
        .map(LeadSubcommand::Handoff);
    let a_tool = string_arg("tool", "TOOL");
    let a_to = string_arg("to", "TOOL");
    let a_ud = long("user-designated")
        .help("Mark as user-designated (supersedes a first-join lead).")
        .switch();
    let a_force = long("force")
        .help("Take the seat from a live incumbent, recorded as a seizure (not a credential).")
        .switch();
    let assign = construct!(a_tool, a_to, a_ud, a_force)
        .map(|(tool, to, user_designated, force)| LeadTargetArgs {
            tool,
            to,
            user_designated,
            force,
        })
        .to_options()
        .descr("Assign the lead (user-designated supersedes first-join).")
        .command("assign")
        .map(LeadSubcommand::Assign);
    let r_tool = string_arg("tool", "TOOL");
    let relinquish = construct!(r_tool)
        .map(|tool| LeadRelinquishArgs { tool })
        .to_options()
        .descr("Relinquish the lead title (reopens the seat).")
        .command("relinquish")
        .map(LeadSubcommand::Relinquish);
    let json = json_flag();
    let subcommand = construct!([show, handoff, assign, relinquish]);
    construct!(json, subcommand).map(|(json, subcommand)| LeadArgs { json, subcommand })
}

fn board_parser() -> impl Parser<BoardArgs> {
    let json = json_flag();
    construct!(BoardArgs { json })
}

fn kind_read_parser() -> impl Parser<KindReadArgs> {
    let json = json_flag();
    let agent_made = bpaf::pure(false);
    let unreviewed = bpaf::pure(false);
    construct!(KindReadArgs {
        json,
        agent_made,
        unreviewed
    })
}

fn decisions_parser() -> impl Parser<KindReadArgs> {
    let json = json_flag();
    let agent_made = long("agent-made")
        .help("List decisions an agent made on its own (status agent-decided), each with the user's review")
        .switch();
    let unreviewed = long("unreviewed")
        .help("List only agent-made decisions that have no user review yet")
        .switch();
    construct!(KindReadArgs {
        json,
        agent_made,
        unreviewed
    })
}

fn route_findings_parser() -> impl Parser<RouteFindingsArgs> {
    let json = json_flag();
    let file = string_arg("file", "PATH");
    let tool =
        optional_string_arg("tool", "TOOL").map(|v| v.unwrap_or_else(|| "unknown".to_string()));
    let verified = long("verified")
        .help("Affirm that FP-adjudication has already happened (required)")
        .switch();
    construct!(json, file, tool, verified).map(|(json, file, tool, verified)| RouteFindingsArgs {
        json,
        file,
        tool,
        verified,
    })
}

// B2: dag parser
fn dag_parser() -> impl Parser<DagArgs> {
    let json = json_flag();
    let run_id = string_arg("run", "RUN_ID");
    construct!(json, run_id).map(|(json, run_id)| DagArgs { json, run_id })
}

// B4: wake-due parser
fn wake_due_parser() -> impl Parser<WakeDueArgs> {
    let json = json_flag();
    let tool = optional_string_arg("tool", "TOOL");
    construct!(json, tool).map(|(json, tool)| WakeDueArgs { json, tool })
}

// Rank-11: mission parser
fn mission_parser() -> impl Parser<MissionArgs> {
    let json = json_flag();
    let set = optional_string_arg("set", "TEXT");
    let tool = optional_string_arg("tool", "TOOL");
    let may = optional_string_arg("may", "TEXT");
    let must_check = optional_string_arg("must-check", "TEXT");
    construct!(json, set, tool, may, must_check).map(|(json, set, tool, may, must_check)| {
        MissionArgs {
            json,
            set,
            tool,
            may,
            must_check,
        }
    })
}

// B13: check-ci parser
fn check_ci_parser() -> impl Parser<CheckCiArgs> {
    let json = json_flag();
    let strict = long("strict")
        .help("Exit 4 when any offender is found (default: exit 0, warn only)")
        .switch();
    let receipt_threshold_secs = string_arg("receipt-threshold-secs", "SECS")
        .parse(|v| {
            v.parse::<u64>().map_err(|_| {
                RallyError::Usage(format!("invalid --receipt-threshold-secs value {v}"))
            })
        })
        .fallback(3600u64);
    construct!(json, strict, receipt_threshold_secs).map(
        |(json, strict, receipt_threshold_secs)| CheckCiArgs {
            json,
            strict,
            receipt_threshold_secs,
        },
    )
}

// Worktree GC parser
fn worktree_gc_parser() -> impl Parser<WorktreeGcArgs> {
    let json = json_flag();
    let apply = long("apply")
        .help(
            "Execute cleanup on each reapable worktree. Default = dry-run (list only, no changes).",
        )
        .switch();
    let ttl_secs = string_arg("ttl", "DURATION")
        .parse(|v: String| {
            // Accept plain seconds ("86400") or human suffixes "24h", "30m", "3600s".
            if let Ok(n) = v.parse::<u64>() {
                return Ok(n);
            }
            if let Some(h) = v.strip_suffix('h') {
                return h
                    .parse::<u64>()
                    .map(|n| n * 3600)
                    .map_err(|_| RallyError::Usage(format!("invalid --ttl value {v}")));
            }
            if let Some(m) = v.strip_suffix('m') {
                return m
                    .parse::<u64>()
                    .map(|n| n * 60)
                    .map_err(|_| RallyError::Usage(format!("invalid --ttl value {v}")));
            }
            if let Some(s) = v.strip_suffix('s') {
                return s
                    .parse::<u64>()
                    .map_err(|_| RallyError::Usage(format!("invalid --ttl value {v}")));
            }
            Err(RallyError::Usage(format!("invalid --ttl value {v}")))
        })
        .fallback(86400u64); // 24 hours
    construct!(json, apply, ttl_secs).map(|(json, apply, ttl_secs)| WorktreeGcArgs {
        json,
        apply,
        ttl_secs,
    })
}

fn worktree_plan_parser() -> impl Parser<WorktreePlanArgs> {
    let json = json_flag();
    let base = optional_string_arg("base", "BRANCH");
    construct!(json, base).map(|(json, base)| WorktreePlanArgs { json, base })
}

fn parse_u64_arg(name: &str, value: String) -> Result<u64> {
    value
        .parse::<u64>()
        .map_err(|_| RallyError::Usage(format!("invalid --{name} value {value}")))
}

fn optional_u64_arg(name: &'static str, metavar: &'static str) -> impl Parser<Option<u64>> {
    string_arg(name, metavar)
        .parse(move |value| parse_u64_arg(name, value))
        .optional()
}

/// BACKLOG S-P3: `rally daemon serve|start|stop|status` — mirrors
/// `status_parser`'s json+subcommand shape.
fn daemon_parser() -> impl Parser<DaemonArgs> {
    let serve_idle = optional_u64_arg("idle-exit-secs", "N");
    let serve_detached = long("detached")
        .help("Internal: set by `rally daemon start`'s spawned child. Omit for a direct foreground invocation.")
        .switch();
    let serve = construct!(serve_idle, serve_detached)
        .map(|(idle_exit_secs, detached)| DaemonServeArgs {
            idle_exit_secs,
            detached,
        })
        .to_options()
        .descr("Run rallyd in the foreground for this repo. Blocks until SIGTERM/SIGINT (or --idle-exit-secs elapses idle). Bypasses the hook-safety watchdog entirely.")
        .command("serve")
        .map(DaemonSubcommand::Serve);

    let start_idle = optional_u64_arg("idle-exit-secs", "N");
    let start = start_idle
        .map(|idle_exit_secs| DaemonStartArgs { idle_exit_secs })
        .to_options()
        .descr("Spawn a detached rallyd for this repo (log -> .rally/rallyd.log, pid -> .rally/rallyd.pid). Returns only after the socket is bound and a ping round-trips.")
        .command("start")
        .map(DaemonSubcommand::Start);

    let stop = bpaf::pure(DaemonSubcommand::Stop)
        .to_options()
        .descr(
            "SIGTERM the running rallyd for this repo and confirm it released the ownership lock.",
        )
        .command("stop");

    let status = bpaf::pure(DaemonSubcommand::Status)
        .to_options()
        .descr("Report whether a live rallyd is serving this repo (pid, socket, wire version).")
        .command("status");

    let json = json_flag();
    let subcommand = construct!([serve, start, stop, status]);
    construct!(json, subcommand).map(|(json, subcommand)| DaemonArgs { json, subcommand })
}

#[cfg(test)]
mod o26_db_only_migration_cli_tests {
    use super::*;

    #[test]
    fn doctor_parses_explicit_db_only_migration_contract() {
        let args = [
            "doctor",
            "--migrate-db-only",
            "--engagement",
            "alpha",
            "--apply",
            "--json",
        ]
        .map(str::to_string);
        let CliParse::Command(command) = parse_cli(&args).expect("migration command parses") else {
            panic!("doctor migration must parse as a command");
        };
        let CliCommand::Doctor(doctor) = *command else {
            panic!("migration flags must route to doctor");
        };
        assert!(doctor.migrate_db_only);
        assert_eq!(doctor.engagement.as_deref(), Some("alpha"));
        assert!(doctor.apply);
        assert!(doctor.json);
    }
}

#[cfg(test)]
mod doctor_claim_selector_cli_tests {
    use super::*;

    #[test]
    fn doctor_parses_exact_claim_selector() {
        let args = [
            "doctor",
            "--reap-stale",
            "--claim-id",
            "claim-123",
            "--json",
        ]
        .map(str::to_string);
        let CliParse::Command(command) = parse_cli(&args).expect("doctor selector parses") else {
            panic!("doctor selector must parse as a command");
        };
        let CliCommand::Doctor(doctor) = *command else {
            panic!("selector flags must route to doctor");
        };
        assert!(doctor.reap_stale);
        assert_eq!(doctor.claim_id.as_deref(), Some("claim-123"));
        assert!(doctor.json);
    }
}

#[cfg(test)]
mod inject_message_cli_tests {
    use super::*;

    fn inject_args(args: &[&str]) -> InjectArgs {
        let args = args
            .iter()
            .map(|value| (*value).to_string())
            .collect::<Vec<_>>();
        let CliParse::Command(command) = parse_cli(&args).expect("inject command parses") else {
            panic!("inject must parse as a command");
        };
        let CliCommand::Inject(args) = *command else {
            panic!("expected inject command");
        };
        args
    }

    #[test]
    fn inject_defaults_to_controlling_directive() {
        let args = inject_args(&["inject", "codex:target", "--text", "work"]);
        assert_eq!(args.intent, MessageIntent::Directive);
        assert_eq!(args.responsibility, WorkResponsibility::Unspecified);
    }

    #[test]
    fn handoff_wait_is_explicit_with_compatible_alias() {
        let args = inject_args(&["inject", "codex:target", "--handoff", "request"]);
        assert!(!args.require_ack);
        for flag in ["--wait-ack", "--require-ack"] {
            let args = inject_args(&["inject", "codex:target", "--handoff", "request", flag]);
            assert!(args.require_ack);
        }
    }

    #[test]
    fn inject_parses_non_controlling_intent_and_scoped_responsibility() {
        let args = inject_args(&[
            "inject",
            "codex:target",
            "--text",
            "evidence",
            "--intent",
            "inform",
            "--responsibility",
            "investigator",
        ]);
        assert_eq!(args.intent, MessageIntent::Inform);
        assert_eq!(args.responsibility, WorkResponsibility::Investigator);
    }
}

#[cfg(test)]
mod run_task_cli_tests {
    use super::*;

    fn run_args(args: &[&str]) -> RunArgs {
        let args = args
            .iter()
            .map(|value| (*value).to_string())
            .collect::<Vec<_>>();
        let CliParse::Command(command) = parse_cli(&args).expect("run command parses") else {
            panic!("run must parse as a command");
        };
        let CliCommand::Run(args) = *command else {
            panic!("expected run command");
        };
        args
    }

    fn session_ensure_args(args: &[&str]) -> SessionEnsureArgs {
        let args = args
            .iter()
            .map(|value| (*value).to_string())
            .collect::<Vec<_>>();
        let CliParse::Command(command) = parse_cli(&args).expect("session ensure parses") else {
            panic!("session ensure must parse as a command");
        };
        let CliCommand::SessionLifecycle(SessionLifecycleArgs {
            subcommand: SessionLifecycleSubcommand::Ensure(args),
            ..
        }) = *command
        else {
            panic!("expected session ensure command");
        };
        args
    }

    #[test]
    fn run_task_prompt_is_explicit_and_plain_run_stays_persistent() {
        let task = run_args(&[
            "run",
            "codex",
            "--task",
            "inspect the graph",
            "--resource",
            "task:graph-root-cause",
        ]);
        assert_eq!(task.task.as_deref(), Some("inspect the graph"));
        assert_eq!(task.resources, ["task:graph-root-cause"]);

        let persistent = run_args(&["run", "codex"]);
        assert!(persistent.task.is_none());
        assert!(persistent.resources.is_empty());
    }

    #[test]
    fn session_ensure_accepts_repeatable_admission_resources() {
        let args = session_ensure_args(&[
            "session",
            "ensure",
            "--tool",
            "aider:reviewer",
            "--resource",
            "task:review",
            "--resource",
            "device:simulator-1",
        ]);
        assert_eq!(args.resources, ["task:review", "device:simulator-1"]);
    }
}
