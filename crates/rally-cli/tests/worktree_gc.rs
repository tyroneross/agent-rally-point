// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Integration tests for `rally worktree gc`.
//!
//! All tests operate on ephemeral git repos in the OS temp dir — they never
//! touch the live agent-rally-point checkout.
//!
//! # Conventions
//! * `init_repo(root)` — bare minimum init: empty commit on `main`.
//! * `make_rally_worktree(repo, session_id)` — provisions a worktree via
//!   `run_worktree::provision`, paralleling what `rally run` does.
//! * `make_rally_worktree_with_commit(...)` — adds one commit so the branch
//!   is unmerged.
//! * All tests gate on `git_available()` so they skip cleanly in sandboxed
//!   CI that has no git binary.

#[path = "../../test-support/temp_root.rs"]
mod temp_root;

use temp_root::TempRoot;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

mod common;
use common::test_git_fixture::fixture_git;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn tmp_dir(label: &str) -> (PathBuf, TempRoot) {
    let root = TempRoot::new(&format!("rally-gctest-{label}"));
    // Keep canonical paths consistent with git worktree list.
    let path = root
        .canonicalize()
        .unwrap_or_else(|_| root.path().to_path_buf());
    (path, root)
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Initialise a bare-minimum git repo: `git init -b main` + initial empty commit.
fn init_repo(root: &Path) {
    fixture_git(root, &["init", "-q", "-b", "main"]);
    fixture_git(root, &["commit", "--allow-empty", "-m", "initial"]);
}

/// Provision a rally-managed worktree (`rally/<session-id>`) using the same
/// `run_worktree::provision` call that `rally run` uses — so tests exercise
/// the real code path.
///
/// Returns the CANONICAL path (symlink-resolved) so assertions match what
/// `git worktree list --porcelain` returns on macOS (/private/var vs /var).
fn make_rally_worktree(repo: &Path, session_id: &str) -> PathBuf {
    fs::create_dir_all(repo.join(".rally").join("worktrees")).unwrap();
    let wt_path = repo.join(".rally").join("worktrees").join(session_id);
    fixture_git(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            &format!("rally/{session_id}"),
            wt_path.to_str().expect("utf8 worktree path"),
            "HEAD",
        ],
    );
    // Canonicalize to match what git returns in --porcelain output.
    wt_path.canonicalize().unwrap_or(wt_path)
}

/// Add one file-commit in the worktree's branch so it is unmerged relative to main.
fn add_commit_in_worktree(wt_path: &Path) {
    fs::write(wt_path.join("wip.txt"), b"work in progress").unwrap();
    fixture_git(wt_path, &["add", "wip.txt"]);
    fixture_git(wt_path, &["commit", "-m", "wip"]);
}

/// Merge a branch into `main` in the canonical repo.
fn merge_branch_into_main(repo: &Path, branch: &str) {
    // Switch canonical to main first (it should already be there), then merge.
    // The canonical repo was never checked out to any branch in the worktree
    // tests — HEAD stays on main.
    fixture_git(
        repo,
        &["merge", "--no-ff", branch, "-m", &format!("Merge {branch}")],
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// A merged worktree (branch fully merged into main) must be listed as a
/// reap candidate on dry-run and must actually be removed on `--apply`.
#[test]
fn merged_worktree_is_reaped_on_apply_listed_on_dry_run() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let (repo, _repo_guard) = tmp_dir("merged-reap");
    init_repo(&repo);
    let wt = make_rally_worktree(&repo, "claude-protocol-claude-01");
    // Add a commit, then merge it so the branch is fully merged.
    add_commit_in_worktree(&wt);
    merge_branch_into_main(&repo, "rally/claude-protocol-claude-01");

    // --- dry-run: worktree must still exist, candidate must be listed ---
    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: false,
        ttl_secs: 24 * 3600,
        now_ts: None,
        presence_facts: vec![],
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    });
    assert!(report.is_ok(), "dry-run must not error: {:?}", report);
    let report = report.unwrap();
    assert!(
        report.candidates.iter().any(|c| c.worktree_path == wt),
        "merged worktree must appear as candidate in dry-run; candidates={:?}",
        report.candidates
    );
    // Dry-run: nothing removed.
    assert!(
        report.reaped.is_empty(),
        "dry-run must not reap anything; reaped={:?}",
        report.reaped
    );
    assert!(wt.exists(), "dry-run must leave worktree intact");

    // --- apply: worktree is removed ---
    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 24 * 3600,
        now_ts: None,
        presence_facts: vec![],
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    });
    assert!(report.is_ok(), "apply must not error: {:?}", report);
    let report = report.unwrap();
    assert!(
        !report.reaped.is_empty(),
        "apply must have reaped at least one worktree"
    );
    assert!(
        !wt.exists(),
        "worktree directory must be gone after --apply"
    );
}

#[test]
fn merged_worktree_with_exact_active_owner_is_retained() {
    if !git_available() {
        return;
    }
    let (repo, _repo_guard) = tmp_dir("merged-live-exact");
    init_repo(&repo);
    let session_id = "codex-exact-01";
    let wt = make_rally_worktree(&repo, session_id);
    add_commit_in_worktree(&wt);
    merge_branch_into_main(&repo, &format!("rally/{session_id}"));
    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 3600,
        now_ts: None,
        presence_facts: vec![],
        managed_owners: Some(vec![rally_cli::worktree_gc::ManagedOwner {
            worktree_path: Some(wt.clone()),
            branch: Some(format!("rally/{session_id}")),
            session_id: session_id.to_string(),
            tool: "codex:exact".to_string(),
            stale_for_secs: None,
        }]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    })
    .unwrap();
    assert!(report.reaped.is_empty());
    assert!(wt.exists());
    assert!(
        report
            .skipped
            .iter()
            .any(|row| row.worktree_path == wt && row.reason.contains(session_id))
    );
}

fn gc_with_owner_stale_for(
    label: &str,
    merged: bool,
    stale_for_secs: Option<u64>,
) -> (PathBuf, rally_cli::worktree_gc::GcReport, TempRoot) {
    let (repo, repo_guard) = tmp_dir(label);
    init_repo(&repo);
    let session_id = "claude-stale-01";
    let wt = make_rally_worktree(&repo, session_id);
    add_commit_in_worktree(&wt);
    if merged {
        merge_branch_into_main(&repo, &format!("rally/{session_id}"));
    }
    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: false,
        ttl_secs: 3600,
        now_ts: None,
        presence_facts: vec![],
        managed_owners: Some(vec![rally_cli::worktree_gc::ManagedOwner {
            worktree_path: Some(wt.clone()),
            branch: Some(format!("rally/{session_id}")),
            session_id: session_id.to_string(),
            tool: "claude_code:stale".to_string(),
            stale_for_secs,
        }]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    })
    .unwrap();
    (wt, report, repo_guard)
}

/// A managed-session record with no stop fact used to hold its worktree for
/// ever, even after the session's backend was gone (three worktrees, 7.5 GiB,
/// held by owners last seen 1 to 7 days earlier on 2026-11-10). An owner that
/// has been stale for 72 hours no longer blocks; every other rule still does.
#[test]
fn owner_stale_for_72_hours_no_longer_retains_a_merged_worktree() {
    if !git_available() {
        return;
    }
    let hours = |n: u64| Some(n * 3600);
    // Live owner (not stale): retained, as before.
    let (wt, report, _guard) = gc_with_owner_stale_for("stale-owner-live", true, None);
    assert!(report.candidates.is_empty());
    assert!(
        report
            .skipped
            .iter()
            .any(|row| row.worktree_path == wt && row.reason.contains("active managed owner"))
    );

    // Stale, but for less than 72 hours: still retained.
    let (wt, report, _guard) = gc_with_owner_stale_for("stale-owner-71h", true, hours(71));
    assert!(report.candidates.is_empty());
    assert!(
        report.skipped.iter().any(|row| row.worktree_path == wt
            && row.reason.contains("active managed owner")
            && row.reason.contains("stale for 71 h")),
        "the dry run says how long the owner has been stale: {:?}",
        report.skipped
    );

    // Stale for 72 hours: a candidate, and the dry run says why.
    let (wt, report, _guard) = gc_with_owner_stale_for("stale-owner-72h", true, hours(72));
    let candidate = report
        .candidates
        .iter()
        .find(|row| row.worktree_path == wt)
        .unwrap_or_else(|| panic!("a 72 h stale owner must not retain: {:?}", report.skipped));
    assert!(
        candidate.reason.contains("claude_code:stale")
            && candidate.reason.contains("stale for 72 h"),
        "{}",
        candidate.reason
    );
    assert!(wt.exists(), "a dry run removes nothing");
}

#[test]
fn owner_stale_for_72_hours_still_retains_an_unmerged_worktree() {
    if !git_available() {
        return;
    }
    let (wt, report, _guard) =
        gc_with_owner_stale_for("stale-owner-unmerged", false, Some(400 * 3600));
    assert!(report.candidates.is_empty());
    assert!(
        report
            .skipped
            .iter()
            .any(|row| row.worktree_path == wt && row.reason.contains("unmerged")),
        "{:?}",
        report.skipped
    );
}

/// The age that releases an owner is only computed when every piece of
/// evidence agrees the session is gone. Each gate below was a way a LIVE
/// session could have been released (independent review, 2026-11-10).
#[test]
fn an_owner_is_only_aged_when_every_sign_says_its_session_is_gone() {
    use rally_cli::worktree_gc::{OwnerSigns, owner_stale_for_secs};
    let now = "2026-11-10T12:00:00Z";
    let gone = |signs_of_life: &[&str]| OwnerSigns {
        probe_says_gone: true,
        probe_is_trusted: true,
        observed_live: false,
        process_inside: Some(false),
        signs_of_life: signs_of_life.iter().map(|s| s.to_string()).collect(),
    };
    // Everything agrees: aged from the NEWEST sign of life.
    assert_eq!(
        owner_stale_for_secs(&gone(&["2026-11-07T12:00:00Z"]), now),
        Some(72 * 3600)
    );
    assert_eq!(
        owner_stale_for_secs(
            &gone(&["2026-11-01T00:00:00Z", "2026-11-10T11:00:00Z"]),
            now
        ),
        Some(3600),
        "a fresh presence, commit or ledger write resets the clock"
    );
    assert_eq!(
        owner_stale_for_secs(
            &gone(&["2026-11-07T12:00:00+00:00", "2026-11-07T03:59:59.250-08:00"]),
            now
        ),
        Some(72 * 3600),
        "offsets and fractional seconds are compared as instants"
    );

    // The backend probe did not say the session is gone.
    let mut signs = gone(&["2026-01-01T00:00:00Z"]);
    signs.probe_says_gone = false;
    assert_eq!(owner_stale_for_secs(&signs, now), None);
    // The verdict is not from a probe that can be trusted for this session:
    // a heartbeat-derived stale, or a ptyd session probed through the default
    // socket instead of the daemon it runs in.
    let mut signs = gone(&["2026-01-01T00:00:00Z"]);
    signs.probe_is_trusted = false;
    assert_eq!(owner_stale_for_secs(&signs, now), None);
    // An independent observation saw the owner's process alive.
    let mut signs = gone(&["2026-01-01T00:00:00Z"]);
    signs.observed_live = true;
    assert_eq!(owner_stale_for_secs(&signs, now), None);
    // A process is working inside the worktree, or that could not be checked.
    let mut signs = gone(&["2026-01-01T00:00:00Z"]);
    signs.process_inside = Some(true);
    assert_eq!(owner_stale_for_secs(&signs, now), None);
    signs.process_inside = None;
    assert_eq!(
        owner_stale_for_secs(&signs, now),
        None,
        "unknown is not 'nobody is there'"
    );

    // Any unreadable sign of life makes the age unknown: it must never be
    // dropped, because the remaining, older signs would overstate the age.
    assert_eq!(
        owner_stale_for_secs(&gone(&["2026-11-01T00:00:00Z", "not a time"]), now),
        None
    );
    // No sign of life at all, a future one, or an unreadable clock: unknown.
    assert_eq!(owner_stale_for_secs(&gone(&[]), now), None);
    assert_eq!(
        owner_stale_for_secs(&gone(&["2026-11-11T00:00:00Z"]), now),
        None
    );
    assert_eq!(
        owner_stale_for_secs(&gone(&["2026-11-07T12:00:00Z"]), "garbage"),
        None
    );
}

/// A commit, checkout or staged change in the worktree is a sign of life even
/// when the session posts nothing to the ledger.
#[test]
fn worktree_activity_times_report_the_latest_commit_and_git_writes() {
    if !git_available() {
        return;
    }
    let (repo, _repo_guard) = tmp_dir("stale-owner-activity");
    init_repo(&repo);
    let wt = make_rally_worktree(&repo, "claude-activity-01");
    add_commit_in_worktree(&wt);
    let times = rally_cli::worktree_gc::worktree_activity_times(&wt, "git");
    assert!(
        times.len() >= 2,
        "commit time and at least one git file time: {times:?}"
    );
    let now = rally_time::Timestamp::now_utc();
    for time in &times {
        let at = rally_time::parse(time).unwrap_or_else(|e| panic!("{time} must be RFC 3339: {e}"));
        let age = (now - at).whole_seconds();
        assert!(
            (0..120).contains(&age),
            "{time} is {age} s old; the commit was just made"
        );
    }
    assert!(
        rally_cli::worktree_gc::worktree_activity_times(&repo.join("missing"), "git").is_empty()
    );
}

/// The working-directory check sees this very test process.
#[test]
fn process_working_directories_include_the_current_process() {
    let cwds = rally_cli::worktree_gc::process_working_directories()
        .expect("lsof is available on the hosts rally supports");
    let here = std::env::current_dir().unwrap().canonicalize().unwrap();
    assert!(
        cwds.iter()
            .any(|cwd| cwd.canonicalize().ok().as_deref() == Some(here.as_path())),
        "this process's working directory {here:?} must be listed"
    );
    assert!(rally_cli::worktree_gc::any_process_inside(&cwds, &here));
    assert!(!rally_cli::worktree_gc::any_process_inside(
        &cwds,
        Path::new("/nonexistent/worktree")
    ));
}

#[test]
fn unavailable_managed_ledger_retains_merged_tree() {
    if !git_available() {
        return;
    }
    let (repo, _repo_guard) = tmp_dir("merged-ledger-unavailable");
    init_repo(&repo);
    let wt = make_rally_worktree(&repo, "codex-ledger-01");
    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 3600,
        now_ts: None,
        presence_facts: vec![],
        managed_owners: None,
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    })
    .unwrap();
    assert!(report.reaped.is_empty());
    assert!(wt.exists());
    assert!(
        report
            .skipped
            .iter()
            .any(|row| row.worktree_path == wt && row.reason.contains("unavailable"))
    );
}

#[test]
fn incomplete_managed_owner_retains_merged_tree() {
    if !git_available() {
        return;
    }
    let (repo, _repo_guard) = tmp_dir("merged-incomplete-owner");
    init_repo(&repo);
    let wt = make_rally_worktree(&repo, "codex-incomplete-01");
    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 3600,
        now_ts: None,
        presence_facts: vec![],
        managed_owners: Some(vec![rally_cli::worktree_gc::ManagedOwner {
            worktree_path: Some(wt.clone()),
            branch: None,
            session_id: "incomplete-01".to_string(),
            tool: "codex:incomplete".to_string(),
            stale_for_secs: None,
        }]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    })
    .unwrap();
    assert!(report.reaped.is_empty());
    assert!(wt.exists());
    assert!(
        report
            .skipped
            .iter()
            .any(|row| row.worktree_path == wt && row.reason.contains("incomplete"))
    );
}

#[test]
fn worktreeless_and_unrelated_owner_records_do_not_retain_merged_tree() {
    if !git_available() {
        return;
    }
    let (repo, _repo_guard) = tmp_dir("merged-worktreeless-owners");
    init_repo(&repo);
    let session_id = "codex-done-01";
    let wt = make_rally_worktree(&repo, session_id);
    add_commit_in_worktree(&wt);
    merge_branch_into_main(&repo, &format!("rally/{session_id}"));
    let owner = |path: Option<PathBuf>, branch: Option<&str>, id: &str| {
        rally_cli::worktree_gc::ManagedOwner {
            worktree_path: path,
            branch: branch.map(str::to_string),
            session_id: id.to_string(),
            tool: format!("claude_code:{id}"),
            stale_for_secs: None,
        }
    };
    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 3600,
        now_ts: None,
        presence_facts: vec![],
        // Sessions that never had a worktree (plain tmux/herdr agents), plus a
        // half-filled record naming some other branch: none names this tree.
        managed_owners: Some(vec![
            owner(None, None, "no-worktree-01"),
            owner(None, None, "no-worktree-02"),
            owner(None, Some("rally/someone-else-01"), "other-01"),
        ]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    })
    .unwrap();
    assert!(
        report.reaped.iter().any(|row| row.worktree_path == wt),
        "merged tree must be reaped; skipped: {:?}",
        report.skipped
    );
    assert!(!wt.exists());
}

#[test]
fn missing_but_registered_tree_is_not_reported_reaped() {
    if !git_available() {
        return;
    }
    let (repo, _repo_guard) = tmp_dir("missing-registered");
    init_repo(&repo);
    let wt = make_rally_worktree(&repo, "codex-missing-01");
    fs::remove_dir_all(&wt).unwrap();
    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 3600,
        now_ts: None,
        presence_facts: vec![],
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    })
    .unwrap();
    assert!(report.reaped.is_empty());
    assert!(report.skipped.iter().any(|row| row.worktree_path == wt));
}

/// An unmerged worktree whose owning agent has LIVE presence (fresh heartbeat)
/// must NEVER be reaped, even with `--apply`.
#[test]
fn unmerged_with_live_owner_is_never_reaped() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let (repo, _repo_guard) = tmp_dir("live-owner");
    init_repo(&repo);
    let wt = make_rally_worktree(&repo, "claude-review-01");
    add_commit_in_worktree(&wt); // make it unmerged

    // Simulate a FRESH heartbeat for the owner tool derived from this branch.
    // Branch = rally/claude-review-01 → agent prefix = claude.
    // We supply a presence fact for tool "claude" with a timestamp that is
    // within the default TTL (24h).
    let now_ts = "2026-06-07T12:00:00Z";
    let fresh_ts = "2026-06-07T11:58:00Z"; // 2 minutes ago — live

    let facts = vec![make_presence_fact("claude", 1, "state=idle", fresh_ts)];

    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 24 * 3600,
        now_ts: Some(now_ts.to_string()),
        presence_facts: facts,
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    });
    assert!(report.is_ok(), "must not error: {:?}", report);
    let report = report.unwrap();

    assert!(
        report.reaped.is_empty(),
        "live-owner unmerged worktree must never be reaped; reaped={:?}",
        report.reaped
    );
    assert!(wt.exists(), "worktree must still exist");

    // Confirm the candidate was skipped and the skip reason mentions liveness.
    let skipped = report.skipped.iter().find(|s| s.worktree_path == wt);
    assert!(
        skipped.is_some(),
        "unmerged+live must appear in skipped list"
    );
    let skip_reason = &skipped.unwrap().reason;
    assert!(
        skip_reason.to_lowercase().contains("live"),
        "skip reason must mention live owner; got: {skip_reason}"
    );
}

/// A stale historical spelling must never release a live agent's merged worktree.
#[test]
fn merged_worktree_with_live_antigravity_alias_is_retained() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let (repo, _guard) = tmp_dir("antigravity-alias");
    init_repo(&repo);
    let wt = make_rally_worktree(&repo, "agy-review-01");
    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo,
        apply: false,
        ttl_secs: 24 * 3600,
        now_ts: Some("2026-06-07T12:00:00Z".into()),
        presence_facts: vec![
            make_presence_fact("agy:old", 1, "state=idle", "2026-06-01T12:00:00Z"),
            make_presence_fact("antigravity:new", 2, "state=idle", "2026-06-07T11:58:00Z"),
        ],
        managed_owners: Some(vec![]),
        git_bin: "git".into(),
        backend_liveness_probe: None,
    })
    .unwrap();
    assert!(report.candidates.is_empty());
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.worktree_path == wt && s.reason.contains("live presence"))
    );
}

/// Stale presence cannot authorize deletion of clean unmerged source.
#[test]
fn unmerged_with_stale_owner_is_retained() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let (repo, _repo_guard) = tmp_dir("stale-owner");
    init_repo(&repo);
    let wt = make_rally_worktree(&repo, "codex-claim-authority-01");
    add_commit_in_worktree(&wt); // make it unmerged

    // Stale heartbeat: 48 hours ago, TTL = 24h → stale.
    let now_ts = "2026-06-07T12:00:00Z";
    let stale_ts = "2026-06-05T12:00:00Z"; // 2 days ago

    let facts = vec![make_presence_fact("codex", 1, "state=idle", stale_ts)];

    // Backend probe: returns true (= backend is DEAD) so the f2 gate lets the
    // reap proceed for this stale unmerged worktree.
    let dead_probe: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| true);

    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 24 * 3600,
        now_ts: Some(now_ts.to_string()),
        presence_facts: facts,
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: Some(dead_probe),
    });
    assert!(report.is_ok(), "must not error: {:?}", report);
    let report = report.unwrap();

    assert!(report.reaped.is_empty());
    assert!(wt.exists(), "unmerged checkout must remain available");
    assert!(
        report
            .skipped
            .iter()
            .any(|s| s.worktree_path == wt && s.reason.contains("unmerged"))
    );
}

/// The default branch (main) and the current worktree (cwd) must never be
/// touched regardless of flags.
#[test]
fn default_branch_and_cwd_worktree_are_never_reaped() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let (repo, _repo_guard) = tmp_dir("never-reap");
    init_repo(&repo);

    // No rally-managed worktrees at all.
    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 24 * 3600,
        now_ts: None,
        presence_facts: vec![],
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    });
    assert!(report.is_ok());
    let report = report.unwrap();
    assert!(
        report.reaped.is_empty(),
        "must not reap the canonical checkout or default branch; reaped={:?}",
        report.reaped
    );
}

/// Dry-run must make absolutely zero filesystem or git changes.
/// After dry-run, the worktree directory must still be present.
#[test]
fn dry_run_makes_no_filesystem_changes() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let (repo, _repo_guard) = tmp_dir("dry-run-noop");
    init_repo(&repo);
    let wt = make_rally_worktree(&repo, "claude-x-01");
    // Merged branch → would be a reap candidate.
    add_commit_in_worktree(&wt);
    merge_branch_into_main(&repo, "rally/claude-x-01");

    // Snapshot branch list before.
    let branches_before = list_branches(&repo);

    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: false, // DRY-RUN
        ttl_secs: 24 * 3600,
        now_ts: None,
        presence_facts: vec![],
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    });
    assert!(report.is_ok());
    let report = report.unwrap();
    assert!(
        report.reaped.is_empty(),
        "dry-run must not reap; reaped={:?}",
        report.reaped
    );

    // Worktree dir must still exist.
    assert!(
        wt.exists(),
        "dry-run must not remove the worktree directory"
    );

    // Branch list must be unchanged.
    let branches_after = list_branches(&repo);
    assert_eq!(
        branches_before, branches_after,
        "dry-run must not modify any branches"
    );
}

/// `--ttl` boundary: a worktree whose owner's last heartbeat is older than
/// the TTL is stale and reapable; one that is newer is live and must be kept.
///
/// Uses distinct agent-type prefixes (claude vs codex) so the owner-prefix
/// extraction unambiguously maps each session to one tool.
#[test]
fn ttl_boundary_respected() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let (repo, _repo_guard) = tmp_dir("ttl-boundary");
    init_repo(&repo);
    // Session IDs: agent prefix is the first `-`-delimited token.
    // "claude-task-01" → prefix "claude" (stale).
    // "codex-task-01"  → prefix "codex"  (live).
    let wt_stale = make_rally_worktree(&repo, "claude-task-01");
    let wt_live = make_rally_worktree(&repo, "codex-task-01");
    add_commit_in_worktree(&wt_stale);
    add_commit_in_worktree(&wt_live);

    let now_ts = "2026-06-07T12:00:00Z";
    // TTL = 1 hour (3600s).
    // claude: 2 hours old → stale → reaped.
    // codex:  30 minutes old → live → kept.
    let stale_ts = "2026-06-07T10:00:00Z"; // 2h ago
    let live_ts = "2026-06-07T11:30:00Z"; // 30m ago

    let facts = vec![
        make_presence_fact("claude", 1, "state=idle", stale_ts),
        make_presence_fact("codex", 2, "state=idle", live_ts),
    ];

    // Backend probe: returns true (dead) so the f2 gate lets the stale
    // claude worktree reap. The live codex worktree never reaches the probe
    // (it's skipped earlier at the live-owner check).
    let dead_probe: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| true);

    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 3600, // 1 hour TTL
        now_ts: Some(now_ts.to_string()),
        presence_facts: facts,
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: Some(dead_probe),
    });
    assert!(report.is_ok(), "must not error: {:?}", report);
    let report = report.unwrap();

    // Both branches contain unmerged commits; TTL does not authorize deletion.
    assert!(
        report.reaped.iter().all(|r| r.worktree_path != wt_stale),
        "stale but unmerged worktree must be retained; reaped={:?}",
        report.reaped
    );
    // codex's worktree is live → kept.
    assert!(
        report.reaped.iter().all(|r| r.worktree_path != wt_live),
        "live worktree must NOT be reaped; reaped={:?}",
        report.reaped
    );
    assert!(wt_live.exists(), "live worktree directory must still exist");
}

// ---------------------------------------------------------------------------
// f1 — live_owner_hyphen_underscore_mismatch_not_reaped
// ---------------------------------------------------------------------------

/// f1 safety fix: branch `rally/claude-code-task-01` derives owner prefix
/// `claude-code` (hyphens).  The tool registered in the room is
/// `claude_code:01` (underscores).  Before the fix, none of the three
/// predicates in `is_owner_live` matched, so a LIVE owner was falsely
/// treated as absent/stale → the worktree was reaped.  After normalizing
/// both sides (replace '-' → '_'), the match succeeds → not reaped.
#[test]
fn live_owner_hyphen_underscore_mismatch_not_reaped() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let (repo, _repo_guard) = tmp_dir("f1-hyphen-underscore");
    init_repo(&repo);
    // Session id uses the multi-word hyphenated form — derive_owner_prefix
    // returns "claude-code" (hyphenated).
    let wt = make_rally_worktree(&repo, "claude-code-task-01");
    add_commit_in_worktree(&wt); // unmerged

    let now_ts = "2026-06-07T12:00:00Z";
    let fresh_ts = "2026-06-07T11:58:00Z"; // 2 min ago — within any TTL

    // Tool name uses underscores, as registered by `rally run claude`
    // (AgentSpec.tool = "claude_code").  This is the mismatch f1 fixes.
    let facts = vec![make_presence_fact(
        "claude_code:01",
        1,
        "state=idle",
        fresh_ts,
    )];

    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 24 * 3600,
        now_ts: Some(now_ts.to_string()),
        presence_facts: facts,
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    });
    assert!(report.is_ok(), "must not error: {:?}", report);
    let report = report.unwrap();

    // The owner is LIVE — the worktree must NOT be reaped.
    assert!(
        report.reaped.is_empty(),
        "f1: live claude_code:01 must protect rally/claude-code-task-01 from reaping; \
         reaped={:?}",
        report.reaped
    );
    assert!(wt.exists(), "worktree directory must still exist");

    // Confirm it landed in skipped with a live-related reason.
    let skipped = report.skipped.iter().find(|s| s.worktree_path == wt);
    assert!(
        skipped.is_some(),
        "f1: worktree must appear in skipped list; skipped={:?}",
        report.skipped
    );
    let reason = &skipped.unwrap().reason;
    assert!(
        reason.to_lowercase().contains("live"),
        "f1: skip reason must mention live owner; got: {reason}"
    );
}

// ---------------------------------------------------------------------------
// f2 — backend_live_stale_by_ttl_not_reaped
// ---------------------------------------------------------------------------

/// f2 safety fix: a worktree whose owner is TTL-stale (no recent heartbeat)
/// but whose backing tmux/cmux session is still live according to the backend
/// probe must NOT be reaped.  The probe returning `false` (backend alive)
/// causes the GC to skip the worktree.
#[test]
fn backend_live_stale_by_ttl_not_reaped() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let (repo, _repo_guard) = tmp_dir("f2-backend-live");
    init_repo(&repo);
    let wt = make_rally_worktree(&repo, "codex-long-run-01");
    add_commit_in_worktree(&wt); // unmerged

    // Agent is stale by TTL — no heartbeat for 48 h.
    let now_ts = "2026-06-07T12:00:00Z";
    let stale_ts = "2026-06-05T12:00:00Z";
    let facts = vec![make_presence_fact("codex", 1, "state=idle", stale_ts)];

    // Backend probe: returns false (= backend IS alive, NOT dead) for this
    // session so the GC must skip it.
    let probe: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|session_id: &str| -> bool {
        // `false` = backend is live (session exists); reaper must skip.
        assert!(
            session_id == "codex-long-run-01",
            "probe called with unexpected session_id: {session_id}"
        );
        false // backend alive → NOT dead
    });

    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 24 * 3600,
        now_ts: Some(now_ts.to_string()),
        presence_facts: facts,
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: Some(probe),
    });
    assert!(report.is_ok(), "must not error: {:?}", report);
    let report = report.unwrap();

    assert!(
        report.reaped.is_empty(),
        "f2: backend-live worktree must not be reaped even when TTL-stale; \
         reaped={:?}",
        report.reaped
    );
    assert!(wt.exists(), "worktree directory must still exist");

    let skipped = report.skipped.iter().find(|s| s.worktree_path == wt);
    assert!(
        skipped.is_some(),
        "f2: worktree must appear in skipped list; skipped={:?}",
        report.skipped
    );
    let reason = &skipped.unwrap().reason;
    assert!(
        reason.to_lowercase().contains("unmerged"),
        "unmerged source must be retained; got: {reason}"
    );
}

// ---------------------------------------------------------------------------
// f3 — bundle_failure_skips_unmerged_worktree
// ---------------------------------------------------------------------------

/// f3 safety fix: when `git bundle` fails (e.g. a fake git that always fails),
/// the worktree must NOT be removed and must appear in `skipped`, not `reaped`,
/// with a warning surfaced.  This prevents silent data loss when the safety
/// bundle cannot be written.
#[test]
fn bundle_failure_skips_unmerged_worktree() {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let (repo, _repo_guard) = tmp_dir("f3-bundle-fail");
    init_repo(&repo);
    let wt = make_rally_worktree(&repo, "claude-bundle-fail-01");
    add_commit_in_worktree(&wt); // unmerged — would require a bundle

    // Write a fake `git` that fails every `bundle create` but succeeds for
    // all other git commands (by delegating to the real git).
    let (fake_git_dir, _fake_git_dir_guard) = tmp_dir("fake-git-bin");
    let fake_git = fake_git_dir.join("git");
    let real_git = Command::new("which")
        .arg("git")
        .output()
        .expect("which git")
        .stdout;
    let real_git_path = String::from_utf8_lossy(&real_git).trim().to_string();
    // Shell wrapper: intercept `git bundle create` and exit 1; delegate rest.
    let script = format!(
        "#!/bin/sh\nif echo \"$*\" | grep -q 'bundle create'; then\n  echo 'fake git: bundle create disabled' >&2\n  exit 1\nfi\nexec {real_git_path} \"$@\"\n"
    );
    fs::write(&fake_git, script.as_bytes()).unwrap();
    // Make executable.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_git, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let stale_ts = "2026-06-05T12:00:00Z"; // 2 days ago — stale
    let now_ts = "2026-06-07T12:00:00Z";
    let facts = vec![make_presence_fact("claude", 1, "state=idle", stale_ts)];

    // Backend probe: returns true (dead) so f2 lets the stale worktree
    // proceed to cleanup(), where the fake git's bundle-fail triggers f3.
    let dead_probe: Arc<dyn Fn(&str) -> bool + Send + Sync> = Arc::new(|_| true);

    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: true,
        ttl_secs: 24 * 3600,
        now_ts: Some(now_ts.to_string()),
        presence_facts: facts,
        managed_owners: Some(vec![]),
        git_bin: fake_git.to_string_lossy().to_string(),
        backend_liveness_probe: Some(dead_probe),
    });
    assert!(report.is_ok(), "must not error: {:?}", report);
    let report = report.unwrap();

    // Worktree must still exist on disk (not removed).
    assert!(
        wt.exists(),
        "f3: worktree must still exist when bundle fails; path={:?}",
        wt
    );
    // Must NOT appear in reaped.
    assert!(
        report.reaped.iter().all(|r| r.worktree_path != wt),
        "f3: worktree with failed bundle must not be counted as reaped; reaped={:?}",
        report.reaped
    );
    // Must appear in skipped.
    let skipped = report.skipped.iter().find(|s| s.worktree_path == wt);
    assert!(
        skipped.is_some(),
        "f3: worktree must appear in skipped list; skipped={:?}",
        report.skipped
    );
    assert!(skipped.unwrap().reason.contains("unmerged"));
}

// ---------------------------------------------------------------------------
// f4 — gc_from_linked_worktree_protects_cwd
// ---------------------------------------------------------------------------

/// f4 safety fix: when `rally worktree gc` runs with `repo_root` pointing at
/// the canonical checkout but the PROCESS CWD is a linked worktree, that
/// linked worktree must be protected (never reaped).  The original code only
/// resolved `--show-toplevel` via `-C repo_root`, so a linked worktree that
/// happened to be the process cwd was not protected.
///
/// The working directory belongs to the whole process, so changing it here
/// would race the other tests in this binary. The test instead runs itself
/// again as a child process that starts inside the linked worktree.
#[test]
fn gc_from_linked_worktree_protects_cwd() {
    const CHILD_REPO: &str = "RALLY_TEST_GC_CWD_REPO";
    if let Some(repo) = std::env::var_os(CHILD_REPO) {
        return assert_gc_protects_cwd(Path::new(&repo));
    }
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let (repo, _repo_guard) = tmp_dir("f4-cwd-protect");
    init_repo(&repo);
    // Create the linked worktree that will be "our" cwd.
    let linked_wt = make_rally_worktree(&repo, "claude-linked-cwd-01");
    add_commit_in_worktree(&linked_wt); // give it an unmerged commit so it's a candidate

    // Taken from the function itself, so a rename or a move to a module
    // cannot leave this selecting nothing.
    let this_test = std::any::type_name_of_val(&gc_from_linked_worktree_protects_cwd)
        .split_once("::")
        .map(|(_, name)| name.to_string())
        .expect("a test function has a crate-qualified name");
    let child = Command::new(std::env::current_exe().unwrap())
        .args([this_test.as_str(), "--exact"])
        .arg("--nocapture")
        .current_dir(&linked_wt)
        .env(CHILD_REPO, &repo)
        .output()
        .expect("run this test again inside the linked worktree");
    let stdout = String::from_utf8_lossy(&child.stdout);
    let stderr = String::from_utf8_lossy(&child.stderr);
    // A name that matched nothing would also exit 0.
    assert!(
        child.status.success() && stdout.contains("1 passed"),
        "child failed\n{stdout}\n{stderr}"
    );
    assert!(
        linked_wt.exists(),
        "f4: cwd linked worktree must still exist after gc"
    );
}

/// The child half: this process's own working directory is the worktree.
fn assert_gc_protects_cwd(repo: &Path) {
    let linked_wt = std::env::current_dir().unwrap().canonicalize().unwrap();
    let now_ts = "2026-06-07T12:00:00Z";
    let stale_ts = "2026-06-05T12:00:00Z"; // owner stale — would reap without f4
    let facts = vec![make_presence_fact("claude", 1, "state=idle", stale_ts)];

    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.to_path_buf(),
        apply: true,
        ttl_secs: 24 * 3600,
        now_ts: Some(now_ts.to_string()),
        presence_facts: facts,
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    });

    assert!(report.is_ok(), "must not error: {:?}", report);
    let report = report.unwrap();

    // The linked worktree (our cwd) must NOT be reaped.
    assert!(
        report.reaped.iter().all(|r| r.worktree_path != linked_wt),
        "f4: linked worktree that is the process cwd must not be reaped; reaped={:?}",
        report.reaped
    );
    // It must appear in skipped with a protection reason.
    let skipped = report.skipped.iter().find(|s| s.worktree_path == linked_wt);
    assert!(
        skipped.is_some(),
        "f4: cwd worktree must appear in skipped list; skipped={:?}",
        report.skipped
    );
    let reason = &skipped.unwrap().reason;
    assert!(
        reason.to_lowercase().contains("current"),
        "f4: skip reason must mention 'current' worktree; got: {reason}"
    );
}

// ---------------------------------------------------------------------------
// Helpers used by tests
// ---------------------------------------------------------------------------

fn make_presence_fact(
    tool: &str,
    seq: i64,
    subject: &str,
    created_at: &str,
) -> rally_cli::worktree_gc::PresenceFact {
    rally_cli::worktree_gc::PresenceFact {
        tool: tool.to_string(),
        seq,
        subject: subject.to_string(),
        created_at: created_at.to_string(),
    }
}

fn list_branches(repo: &Path) -> Vec<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["branch", "--format=%(refname:short)"])
        .output()
        .expect("git branch");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .tap_mut(|v| v.sort())
}

trait TapMut {
    fn tap_mut(self, f: impl FnOnce(&mut Self)) -> Self;
}

impl<T> TapMut for T {
    fn tap_mut(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }
}

/// A dry run says, per candidate, whether cleanup would remove it and which
/// rule covers each leftover. A previous `--apply` reaped nothing and gave no
/// reason until it had run.
#[test]
fn dry_run_names_the_rule_for_each_leftover_and_says_what_would_be_retained() {
    if !git_available() {
        return;
    }
    let (repo, _repo_guard) = tmp_dir("dry-run-leftovers");
    init_repo(&repo);
    fs::write(
        repo.join(".gitignore"),
        ".rally/\n.DS_Store\nvendor/\nnotes/\n",
    )
    .unwrap();
    fixture_git(&repo, &["add", ".gitignore"]);
    fixture_git(&repo, &["commit", "-m", "ignore"]);
    fs::create_dir_all(repo.join(".rally")).unwrap();
    fs::write(
        repo.join(".rally/config.json"),
        r#"{"worktree_cleanup": {"disposable_paths": ["vendor/zed", ".bookmark", "my folder"]}}"#,
    )
    .unwrap();
    let merged_worktree = |session_id: &str| {
        let wt = make_rally_worktree(&repo, session_id);
        let file = format!("{session_id}.txt");
        fs::write(wt.join(&file), b"work").unwrap();
        fixture_git(&wt, &["add", &file]);
        fixture_git(&wt, &["commit", "-m", "work"]);
        merge_branch_into_main(&repo, &format!("rally/{session_id}"));
        wt
    };
    let clean = merged_worktree("codex-clean-01");
    fs::write(clean.join(".DS_Store"), b"finder").unwrap();
    fs::create_dir_all(clean.join("vendor/zed")).unwrap();
    fs::write(clean.join("vendor/zed/lib.rs"), b"fetched").unwrap();
    let kept = merged_worktree("codex-kept-01");
    fs::write(kept.join(".DS_Store"), b"finder").unwrap();
    fs::create_dir_all(kept.join("notes")).unwrap();
    fs::write(kept.join("notes/keep.md"), b"notes").unwrap();
    let dirty = merged_worktree("codex-dirty-01");
    fs::write(dirty.join("untracked.txt"), b"work").unwrap();

    let report = rally_cli::worktree_gc::run_gc(rally_cli::worktree_gc::GcConfig {
        repo_root: repo.clone(),
        apply: false,
        ttl_secs: 3600,
        now_ts: None,
        presence_facts: vec![],
        managed_owners: Some(vec![]),
        git_bin: "git".to_string(),
        backend_liveness_probe: None,
    })
    .unwrap();
    assert_eq!(report.candidates.len(), 3);
    let note = |wt: &Path| {
        report
            .warnings
            .iter()
            .find(|line| line.contains(wt.to_str().unwrap()))
            .unwrap_or_else(|| panic!("no dry-run note for {wt:?}: {:?}", report.warnings))
            .clone()
    };
    let clean_note = note(&clean);
    assert!(
        clean_note.contains("would be removed: 2 disposable leftover(s)")
            && clean_note.contains("host-cache 1")
            && clean_note.contains("configured 1"),
        "{clean_note}"
    );
    let kept_note = note(&kept);
    assert!(
        kept_note.contains("would be retained: 1 gitignored path(s) not disposable: notes/keep.md"),
        "{kept_note}"
    );
    assert!(
        note(&dirty).contains("would be retained: uncommitted or untracked files"),
        "{}",
        note(&dirty)
    );
    // A rejected entry is reported once, before anything is removed.
    for entry in ["\".bookmark\"", "\"my folder\""] {
        let hits = report
            .warnings
            .iter()
            .filter(|line| line.contains("ignored worktree_cleanup") && line.contains(entry))
            .count();
        assert_eq!(hits, 1, "{entry}: {:?}", report.warnings);
    }
    assert!(
        clean.exists() && kept.exists() && dirty.exists(),
        "a dry run removes nothing"
    );
}
