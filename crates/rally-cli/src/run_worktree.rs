// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Per-agent linked-worktree provisioning for `rally run` (Phase 1b).
//!
//! The structural fix for the shared-branch hazard detected by
//! `worktree_guard.rs`: instead of every agent launching with `cwd =
//! <repo root>` on whatever branch happens to be checked out, each agent
//! gets its OWN linked git worktree on its OWN branch.  All agents still
//! share ONE coordination room because Rally resolves the room via the
//! git common-dir — see `git_common_repo_root` in `lib.rs` and the test
//! `linked_git_worktree_uses_common_room` in `tests/user_journey.rs`.
//!
//! # Layout
//! Worktrees live under `<repo-common-dir-parent>/.rally/worktrees/<session-id>/`
//! so they sit beside the existing `.rally/log/` ledger and share the
//! `.<toolname>/` storage convention.  `.rally/worktrees/` is hidden from
//! the user's tracked tree by git's normal ignore of nested worktree
//! folders (linked-worktree `.git` files are non-tracked).
//!
//! # Branch naming
//! `rally/<session-id>`.  Created off the run base (the current HEAD of
//! the canonical checkout — typically `main` or whatever branch the
//! caller had checked out when invoking `rally run`).
//!
//! # Fail-closed
//! `provision()` returns an error whenever it cannot create the worktree
//! — the caller is expected to surface that error rather than silently
//! launching the agent into the shared checkout.  The deliberate
//! opt-out is `--shared` / `--no-worktree` on `rally run`.
//!
//! # Cleanup
//! `cleanup()` retains dirty or unmerged worktrees for explicit review.
//! It only removes clean worktrees whose branch is merged into a known target.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{RallyError, Result};

/// Outcome of a successful worktree provisioning.
#[derive(Clone, Debug)]
pub(crate) struct ProvisionedWorktree {
    /// Absolute filesystem path to the linked worktree (agent's `cwd`).
    pub(crate) path: PathBuf,
    /// Per-agent branch name (e.g. `rally/claude-reviewer-01`).
    pub(crate) branch: String,
    /// The ref selected at creation, independent of the caller's later HEAD.
    pub(crate) merge_target_ref: Option<String>,
    pub(crate) merge_target_commit: String,
}

/// Compute the directory under which all per-agent worktrees live for the
/// given coordination-room parent (i.e. the parent of `.rally/` — the
/// canonical-clone root).
pub(crate) fn worktrees_root(repo_root: &Path) -> PathBuf {
    repo_root.join(".rally").join("worktrees")
}

/// Compute the worktree path for a session WITHOUT creating it.
///
/// Used in dry-run mode so the envelope can advertise the planned path
/// without touching the filesystem.
pub(crate) fn planned_worktree_path(repo_root: &Path, session_id: &str) -> PathBuf {
    worktrees_root(repo_root).join(sanitize_session_id(session_id))
}

/// Compute the per-agent branch name for a session.
pub(crate) fn planned_branch_name(session_id: &str) -> String {
    format!("rally/{}", sanitize_session_id(session_id))
}

/// Provision a dedicated linked worktree for an agent session.
///
/// Side effects on success:
/// 1. `.rally/worktrees/` (parent dir) is created.
/// 2. `git worktree add -b <branch> <path> <base>` runs successfully.
///
/// Returns the absolute path of the worktree and the branch it lives on.
/// On failure, returns a `RallyError` describing what went wrong; the
/// caller MUST treat this as fail-closed and surface the error rather
/// than silently launching in the shared checkout.
pub(crate) fn provision(
    repo_root: &Path,
    session_id: &str,
    git_bin: &str,
) -> Result<ProvisionedWorktree> {
    let parent = worktrees_root(repo_root);
    std::fs::create_dir_all(&parent).map_err(|err| {
        RallyError::Message(format!(
            "rally run: could not create worktrees parent {}: {err}",
            parent.display()
        ))
    })?;

    let path = parent.join(sanitize_session_id(session_id));
    if path.exists() {
        return Err(RallyError::Message(format!(
            "rally run: worktree path {} already exists; refusing to clobber. \
Run `git worktree remove --force` against it first, or pick a different session id.",
            path.display()
        )));
    }
    let branch = planned_branch_name(session_id);
    let base = run_base(repo_root, git_bin).unwrap_or_else(|_| "HEAD".to_string());
    let merge_target_ref = (base != "HEAD").then(|| base.clone());
    let merge_target_commit = git_output(repo_root, git_bin, &["rev-parse", &base])?;

    // `git worktree add -b <branch> <path> <base>` creates the branch off
    // <base> and checks it out into <path> in one shot. Fails if the
    // branch already exists — that's the safety we want.
    let output = Command::new(git_bin)
        .arg("-C")
        .arg(repo_root)
        .arg("worktree")
        .arg("add")
        .arg("-b")
        .arg(&branch)
        .arg(&path)
        // Check out the recorded SHA, not the branch name, so a base that moves
        // between rev-parse and worktree add cannot desync the checkout from the record.
        .arg(merge_target_commit.trim())
        .output()
        .map_err(|err| {
            RallyError::Message(format!(
                "rally run: failed to invoke `{git_bin} worktree add`: {err}"
            ))
        })?;
    if !output.status.success() {
        return Err(RallyError::Message(format!(
            "rally run: `git worktree add` failed (status {}): {}. \
The default is per-agent worktree isolation; pass --shared to opt out.",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(ProvisionedWorktree {
        path,
        branch,
        merge_target_ref,
        merge_target_commit: merge_target_commit.trim().to_string(),
    })
}

/// Outcome of a cleanup attempt; informational only.
///
/// Fields are surfaced for inspection by tests and for future logging
/// hooks (e.g. `rally stop --json` could echo them).  The current
/// production callers discard the outcome — cleanup is best-effort and
/// must not block `rally stop`.
#[derive(Clone, Debug)]
pub(crate) struct CleanupOutcome {
    /// True when the worktree directory was removed (or did not exist).
    pub(crate) worktree_removed: bool,
    /// True when the per-agent branch was deleted (it was fully merged
    /// into the run base or empty). False when the branch was retained
    /// because it carried unmerged commits.
    pub(crate) branch_deleted: bool,
    /// Optional safety bundle. Implicit cleanup now retains unmerged source,
    /// so this is always `None` and remains only for disposition compatibility.
    pub(crate) bundle_path: Option<PathBuf>,
    /// Non-fatal warnings collected during cleanup.
    pub(crate) warnings: Vec<String>,
    pub(crate) merged: Option<bool>,
    pub(crate) dirty: Option<bool>,
    pub(crate) reason: &'static str,
}

/// Remove a per-agent worktree and its branch (when safe).
///
/// Dirty or unmerged worktrees retain their checkout and recovery path.
/// Then non-forcing `git worktree remove` performs Git's own final dirtiness
/// check before removing the worktree directory, and (when safe) `git branch
/// -d` removes the branch.
///
/// This function is best-effort: errors are folded into the `warnings`
/// list rather than returned, so a stale leftover worktree never
/// blocks `rally stop` from completing.
pub(crate) fn cleanup(
    repo_root: &Path,
    worktree_path: &Path,
    branch: &str,
    git_bin: &str,
) -> CleanupOutcome {
    let base = run_base(repo_root, git_bin)
        .ok()
        .filter(|base| base != "HEAD");
    cleanup_against(repo_root, worktree_path, branch, base.as_deref(), git_bin)
}

/// Implicit lifecycle cleanup uses the recorded creation target. Legacy sessions
/// without that ref retain their source rather than guessing from a moving HEAD.
pub(crate) fn cleanup_against(
    repo_root: &Path,
    worktree_path: &Path,
    branch: &str,
    target_ref: Option<&str>,
    git_bin: &str,
) -> CleanupOutcome {
    let mut warnings = Vec::new();
    // Extra disposable paths come from the main repo's own config only: never
    // the user-level config, and never the worktree being removed.
    let (rules, rejected) = configured_rules(repo_root, worktree_path);
    for entry in &rejected {
        warnings.push(rejected_entry_note(entry));
    }

    // A missing directory may still be registered as a prunable Git worktree.
    // Implicit cleanup never claims it was removed or deletes its branch.
    if !worktree_path.exists() {
        warnings.push(format!("rally stop: worktree path {} is missing; inspect Git registration before explicit prune", worktree_path.display()));
        return CleanupOutcome {
            worktree_removed: false,
            branch_deleted: false,
            bundle_path: None,
            warnings,
            merged: None,
            dirty: None,
            reason: "path_missing_registration_unverified",
        };
    }

    // Never force-remove a dirty worktree. A bundle protects commits, but it
    // cannot preserve modified or untracked files. If status cannot be read,
    // retain the worktree as the conservative recovery path.
    //
    // Gitignored files are also retained: agents keep local memory, run state
    // and env files there, and non-forcing `git worktree remove` deletes them
    // without complaint. They are listed for review, never removed.
    if worktree_path.exists() {
        let status = Command::new(git_bin)
            .arg("-C")
            .arg(worktree_path)
            .args([
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--ignored",
            ])
            .output();
        let ignored_only = |stdout: &[u8]| {
            let text = String::from_utf8_lossy(stdout);
            let mut lines = text.lines().filter(|line| !line.is_empty()).peekable();
            lines.peek().is_some() && lines.all(|line| line.starts_with("!! "))
        };
        match status {
            Ok(out) if out.status.success() && out.stdout.is_empty() => {}
            Ok(out)
                if out.status.success()
                    && ignored_only(&out.stdout)
                    && all_disposable_ignored(worktree_path, &out.stdout, &rules) => {}
            Ok(out) if out.status.success() && ignored_only(&out.stdout) => {
                let text = String::from_utf8_lossy(&out.stdout);
                let ignored: Vec<&str> = text
                    .lines()
                    .filter_map(|line| line.strip_prefix("!! "))
                    .filter(|path| !is_disposable_ignored(worktree_path, path, &rules))
                    .collect();
                let sample = ignored
                    .iter()
                    .take(5)
                    .copied()
                    .collect::<Vec<_>>()
                    .join(", ");
                let more = ignored.len().saturating_sub(5);
                warnings.push(format!(
                    "rally stop: retained worktree {} because it holds {} gitignored path(s) for review: {sample}{}",
                    worktree_path.display(),
                    ignored.len(),
                    if more > 0 { format!(" (+{more} more)") } else { String::new() }
                ));
                return CleanupOutcome {
                    worktree_removed: false,
                    branch_deleted: false,
                    bundle_path: None,
                    warnings,
                    merged: None,
                    dirty: Some(false),
                    reason: "ignored_files",
                };
            }
            Ok(out) if out.status.success() => {
                warnings.push(format!(
                    "rally stop: retained dirty worktree for recovery at {}",
                    worktree_path.display()
                ));
                return CleanupOutcome {
                    worktree_removed: false,
                    branch_deleted: false,
                    bundle_path: None,
                    warnings,
                    merged: None,
                    dirty: Some(true),
                    reason: "dirty",
                };
            }
            Ok(out) => {
                warnings.push(format!(
                    "rally stop: could not inspect worktree {}; retained it for recovery: {}",
                    worktree_path.display(),
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
                return CleanupOutcome {
                    worktree_removed: false,
                    branch_deleted: false,
                    bundle_path: None,
                    warnings,
                    merged: None,
                    dirty: None,
                    reason: "inspection_failed",
                };
            }
            Err(err) => {
                warnings.push(format!(
                    "rally stop: could not inspect worktree {}; retained it for recovery: {err}",
                    worktree_path.display()
                ));
                return CleanupOutcome {
                    worktree_removed: false,
                    branch_deleted: false,
                    bundle_path: None,
                    warnings,
                    merged: None,
                    dirty: None,
                    reason: "inspection_failed",
                };
            }
        }
    }
    let Some(base) = target_ref else {
        warnings.push(format!(
            "rally stop: no recorded merge target for {}; retained it for review",
            worktree_path.display()
        ));
        return CleanupOutcome {
            worktree_removed: false,
            branch_deleted: false,
            bundle_path: None,
            warnings,
            merged: None,
            dirty: Some(false),
            reason: "merge_target_unknown",
        };
    };
    match branch_has_unmerged(repo_root, branch, base, git_bin) {
        Some(false) => {}
        Some(true) => {
            warnings.push(format!(
                "rally stop: retained unmerged worktree for review at {} (branch {branch}, target {base}); \
after merging or deleting {branch}, `rally worktree gc --apply` removes it",
                worktree_path.display()
            ));
            return CleanupOutcome {
                worktree_removed: false,
                branch_deleted: false,
                bundle_path: None,
                warnings,
                merged: Some(false),
                dirty: Some(false),
                reason: "unmerged",
            };
        }
        None => {
            warnings.push(format!(
                "rally stop: could not verify merge status of {branch} against {base}; retained {}",
                worktree_path.display()
            ));
            return CleanupOutcome {
                worktree_removed: false,
                branch_deleted: false,
                bundle_path: None,
                warnings,
                merged: None,
                dirty: Some(false),
                reason: "merge_status_unknown",
            };
        }
    }

    // 2. Remove the worktree directory without --force. Git performs the
    //    final dirtiness check, closing the gap between our diagnostic preflight
    //    above and the removal attempt. A refusal retains the recovery path;
    //    never fall back to remove_dir_all because it cannot protect a writer
    //    racing with cleanup.
    let mut worktree_removed = false;
    if worktree_path.exists() {
        let remove = Command::new(git_bin)
            .arg("-C")
            .arg(repo_root)
            .arg("worktree")
            .arg("remove")
            .arg(worktree_path)
            .output();
        match remove {
            Ok(out) if out.status.success() => worktree_removed = true,
            Ok(out) => {
                warnings.push(format!(
                    "rally stop: `git worktree remove {}` refused cleanup; retained it for recovery: {}",
                    worktree_path.display(),
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Err(err) => warnings.push(format!(
                "rally stop: could not invoke git worktree remove: {err}"
            )),
        }
    }

    // 3. Delete the branch if it's empty (-d is safe; refuses on unmerged).
    let mut branch_deleted = false;
    if worktree_removed {
        let delete = Command::new(git_bin)
            .arg("-C")
            .arg(repo_root)
            .arg("branch")
            .arg("-d")
            .arg(branch)
            .output();
        match delete {
            Ok(out) if out.status.success() => branch_deleted = true,
            Ok(out) => {
                // Not fatal — the branch may already be gone, or git may
                // disagree about its mergedness.  We retain it and warn.
                let stderr = String::from_utf8_lossy(&out.stderr);
                if stderr.contains("not found") || stderr.contains("did not match") {
                    branch_deleted = true; // already absent.
                } else {
                    warnings.push(format!(
                        "rally stop: `git branch -d {branch}` failed: {}",
                        stderr.trim()
                    ));
                }
            }
            Err(err) => warnings.push(format!("rally stop: could not invoke git branch -d: {err}")),
        }
    }

    CleanupOutcome {
        worktree_removed,
        branch_deleted,
        bundle_path: None,
        warnings,
        merged: Some(true),
        dirty: Some(false),
        reason: if worktree_removed {
            "removed"
        } else {
            "remove_failed"
        },
    }
}

/// Sanitize a session id for use as a path / branch component.
///
/// Keeps alphanumerics, `-`, `_`, and `.`; replaces everything else
/// with `-`. Defensive: session ids are already constrained upstream,
/// but a worktree path landing on disk deserves an explicit filter.
fn sanitize_session_id(session_id: &str) -> String {
    session_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

/// The git ref the run worktree branches off of.
///
/// We resolve in order: the canonical checkout's current HEAD branch,
/// then `main`, then `master`, then literal `HEAD`.  Using the
/// canonical checkout's HEAD lets a developer who has already moved
/// their checkout to a feature branch run a child agent off that
/// branch rather than off `main`.
fn run_base(repo_root: &Path, git_bin: &str) -> Result<String> {
    let head = git_output(repo_root, git_bin, &["symbolic-ref", "--short", "HEAD"]);
    if let Ok(value) = head {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    for candidate in ["main", "master"] {
        if git_output(
            repo_root,
            git_bin,
            &["rev-parse", "--verify", "--quiet", candidate],
        )
        .is_ok()
        {
            return Ok(candidate.to_string());
        }
    }
    Ok("HEAD".to_string())
}

fn branch_has_unmerged(repo_root: &Path, branch: &str, base: &str, git_bin: &str) -> Option<bool> {
    // `git rev-list <base>..<branch>` lists commits on branch not on base.
    // Empty output → branch is fully merged into base → safe to delete.
    let range = format!("{base}..{branch}");
    match git_output(repo_root, git_bin, &["rev-list", "--count", &range]) {
        Ok(stdout) => stdout.trim().parse::<u64>().ok().map(|count| count > 0),
        Err(_) => None,
    }
}

fn git_output(repo_root: &Path, git_bin: &str, args: &[&str]) -> Result<String> {
    let owned_args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let output = Command::new(git_bin)
        .arg("-C")
        .arg(repo_root)
        .args(&owned_args)
        .output()
        .map_err(|err| RallyError::Message(format!("invoke {git_bin}: {err}")))?;
    if !output.status.success() {
        return Err(RallyError::Message(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

/// Build-output folders a build regenerates, each paired with the manifest
/// that must sit beside it. Only a folder next to its manifest counts, so a
/// hand-made `target/` with notes in it still retains the worktree.
const REGENERABLE_BUILD_OUTPUT: &[(&str, &str)] = &[
    ("target", "Cargo.toml"),
    (".build", "Package.swift"),
    ("node_modules", "package.json"),
];

/// True when `rel` (a `git status --ignored` path) lies inside a regenerable
/// build-output folder of `worktree`.
fn is_regenerable_build_output(worktree: &Path, rel: &str) -> bool {
    let mut parent = worktree.to_path_buf();
    for component in Path::new(rel.trim_end_matches('/')).components() {
        let name = component.as_os_str();
        if REGENERABLE_BUILD_OUTPUT
            .iter()
            .any(|(dir, manifest)| name == OsStr::new(dir) && parent.join(manifest).is_file())
        {
            return true;
        }
        parent.push(name);
    }
    false
}

/// True when `rel` is per-session bookkeeping a hook writes into every
/// worktree an agent runs in, and that holds nothing once the session ends:
/// Rally's own once-per-session notice markers (`.rally/.hook-seen/<file>`)
/// and the Bookmark plugin's per-session counter file
/// (`.bookmark/sessions/<id>/state.json`). Every other path under `.rally/`
/// or `.bookmark/` (snapshots, notes) still retains the worktree.
///
/// Two Build Loop hook files are the same kind of bookkeeping: the hook
/// throttle's empty per-session stamp
/// (`.build-loop/rally-hook-throttle/<id>.stamp`) and the cached routing
/// verdict (`.build-loop/routing/last-verdict.json`, rewritten on each prompt;
/// the prompt it copies is also in the session transcript). Only these exact
/// paths: other `.build-loop/` content has held notes worth keeping.
fn is_session_bookkeeping(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    let named = |part: &str| !part.is_empty() && part != "." && part != "..";
    match parts.as_slice() {
        [".rally", ".hook-seen", file] => named(file),
        [".bookmark", "sessions", id, "state.json"] => named(id),
        [".build-loop", "rally-hook-throttle", file] => {
            file.strip_suffix(".stamp").is_some_and(named)
        }
        [".build-loop", "routing", "last-verdict.json"] => true,
        _ => false,
    }
}

/// True when `rel` is a file the host or an interpreter recreates on its own:
/// Finder's `.DS_Store`, or Python bytecode (`*.pyc`, anything inside a
/// `__pycache__` folder).
fn is_host_cache(rel: &str) -> bool {
    let is_dir = rel.ends_with('/');
    let path = Path::new(rel.trim_end_matches('/'));
    if path
        .components()
        .any(|component| component.as_os_str() == OsStr::new("__pycache__"))
    {
        return true;
    }
    if is_dir {
        return false;
    }
    path.file_name() == Some(OsStr::new(".DS_Store")) || path.extension() == Some(OsStr::new("pyc"))
}

/// Why an ignored path may be removed with its worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum DisposableRule {
    BuildOutput,
    SessionBookkeeping,
    HostCache,
    CacheDirTag,
    Configured,
}

impl DisposableRule {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::BuildOutput => "build-output",
            Self::SessionBookkeeping => "session-bookkeeping",
            Self::HostCache => "host-cache",
            Self::CacheDirTag => "cachedir-tag",
            Self::Configured => "configured",
        }
    }
}

/// Per-repo additions to the built-in disposable rules: validated entries of
/// `worktree_cleanup.disposable_paths` in the main repo's `.rally/config.json`.
#[derive(Clone, Debug, Default)]
pub(crate) struct DisposableRules {
    pub(crate) configured: Vec<String>,
}

/// A configured disposable path, normalised, or `None` when it is not a plain
/// repo-relative path: empty, absolute, `.`, containing `..` or an empty
/// component, under `.git`, or carrying a glob character (entries are literal
/// paths, so a glob would silently match nothing or the wrong thing).
pub(crate) fn valid_disposable_entry(entry: &str) -> Option<String> {
    let entry = entry.trim().trim_end_matches('/');
    if entry.is_empty() || entry.starts_with('/') || entry.contains(['*', '?', '[', '\\', '"']) {
        return None;
    }
    // git quotes a path holding whitespace, a control character or a
    // non-ASCII character in its status output, so such an entry could never
    // match: refuse it loudly instead of accepting a rule that does nothing.
    if entry
        .chars()
        .any(|c| !c.is_ascii() || c.is_ascii_whitespace() || c.is_ascii_control())
    {
        return None;
    }
    let parts: Vec<&str> = entry.split('/').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return None;
    }
    // Never the repository itself, and never the folders where agents keep
    // notes and session state: those are covered only by the exact built-in
    // bookkeeping rules.
    if PROTECTED_FIRST_COMPONENTS.contains(&parts[0]) {
        return None;
    }
    Some(parts.join("/"))
}

/// First path components a configured entry may never name.
const PROTECTED_FIRST_COMPONENTS: &[&str] = &[".git", ".rally", ".bookmark", ".build-loop"];

/// The repo's configured disposable paths for removing `worktree_path`, and
/// the entries rejected as malformed. The list is honoured only when
/// `repo_root` is a different checkout from the worktree being removed: a
/// caller that could not resolve the main repository must not let the worktree
/// authorise its own deletion.
fn configured_rules(repo_root: &Path, worktree_path: &Path) -> (DisposableRules, Vec<String>) {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if canonical(repo_root).starts_with(canonical(worktree_path)) {
        return (DisposableRules::default(), Vec::new());
    }
    let (configured, rejected) = crate::hooks_config::worktree_disposable_paths(repo_root);
    (DisposableRules { configured }, rejected)
}

pub(crate) fn rejected_entry_note(entry: &str) -> String {
    format!(
        "rally: ignored worktree_cleanup.disposable_paths entry {entry:?}: it must be a plain ASCII path relative to the repository, with no spaces, globs or '..', and not under .git, .rally, .bookmark or .build-loop"
    )
}

/// True when `rel` is, or lies inside, a nested git repository in the
/// worktree. A nested clone can hold commits and stashes that exist nowhere
/// else, so neither a configured path nor a cache tag makes it disposable.
fn is_in_nested_repository(worktree: &Path, rel: &str) -> bool {
    let mut path = worktree.to_path_buf();
    for component in Path::new(rel.trim_end_matches('/')).components() {
        path.push(component.as_os_str());
        if std::fs::symlink_metadata(path.join(".git")).is_ok() {
            return true;
        }
    }
    false
}

/// Reads only the signature's length: a tag file can be any size.
fn starts_with_cachedir_signature(tag: &Path) -> bool {
    use std::io::Read;
    let mut head = Vec::with_capacity(CACHEDIR_TAG_SIGNATURE.len());
    std::fs::File::open(tag)
        .and_then(|file| {
            file.take(CACHEDIR_TAG_SIGNATURE.len() as u64)
                .read_to_end(&mut head)
        })
        .is_ok()
        && head == CACHEDIR_TAG_SIGNATURE
}

/// True when `rel` or any folder above it (inside the worktree) is a symlink.
/// A rule that matched through a symlink could reach outside the worktree.
fn passes_through_symlink(worktree: &Path, rel: &str) -> bool {
    let mut path = worktree.to_path_buf();
    for component in Path::new(rel.trim_end_matches('/')).components() {
        path.push(component.as_os_str());
        if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return true;
        }
    }
    false
}

/// True when `rel` is one of the repo's configured disposable paths or lies
/// beneath one, reached without any symlink.
fn is_configured_disposable(worktree: &Path, rel: &str, rules: &DisposableRules) -> bool {
    let path = rel.trim_end_matches('/');
    rules.configured.iter().any(|entry| {
        (path == entry
            || path
                .strip_prefix(entry.as_str())
                .is_some_and(|rest| rest.starts_with('/')))
            && !passes_through_symlink(worktree, path)
    })
}

/// First bytes of a valid `CACHEDIR.TAG` (the Cache Directory Tagging
/// Specification): the folder holding it is a cache and may be discarded.
const CACHEDIR_TAG_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// True when `rel` lies in a folder, below the worktree root, that carries a
/// valid `CACHEDIR.TAG`. The worktree root itself never counts: a tag there
/// would make every ignored file disposable.
fn is_in_tagged_cache_dir(worktree: &Path, rel: &str) -> bool {
    let is_dir = rel.ends_with('/');
    let path = Path::new(rel.trim_end_matches('/'));
    let mut folder = if is_dir { Some(path) } else { path.parent() };
    while let Some(dir) = folder {
        if dir.as_os_str().is_empty() {
            break;
        }
        if !passes_through_symlink(worktree, &dir.to_string_lossy()) {
            let tag = worktree.join(dir).join("CACHEDIR.TAG");
            let plain_file =
                std::fs::symlink_metadata(&tag).is_ok_and(|meta| meta.file_type().is_file());
            if plain_file && starts_with_cachedir_signature(&tag) {
                return true;
            }
        }
        folder = dir.parent();
    }
    false
}

/// The rule that makes `rel` disposable, if any: removing it loses nothing a
/// build, a new session or the host cannot recreate, or the repo listed it.
pub(crate) fn disposable_rule(
    worktree: &Path,
    rel: &str,
    rules: &DisposableRules,
) -> Option<DisposableRule> {
    if is_regenerable_build_output(worktree, rel) {
        Some(DisposableRule::BuildOutput)
    } else if is_session_bookkeeping(rel) {
        Some(DisposableRule::SessionBookkeeping)
    } else if is_host_cache(rel) {
        Some(DisposableRule::HostCache)
    } else if is_in_nested_repository(worktree, rel) {
        None
    } else if is_in_tagged_cache_dir(worktree, rel) {
        Some(DisposableRule::CacheDirTag)
    } else if is_configured_disposable(worktree, rel, rules) {
        Some(DisposableRule::Configured)
    } else {
        None
    }
}

fn is_disposable_ignored(worktree: &Path, rel: &str, rules: &DisposableRules) -> bool {
    disposable_rule(worktree, rel, rules).is_some()
}

/// True when every ignored path in porcelain `stdout` is disposable, so
/// removing the worktree loses nothing a build or a new session cannot recreate.
fn all_disposable_ignored(worktree: &Path, stdout: &[u8], rules: &DisposableRules) -> bool {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("!! "))
        .all(|path| is_disposable_ignored(worktree, path, rules))
}

/// What a merged worktree would leave behind, for a dry run to report: each
/// gitignored path with the rule that makes it disposable (or none), and
/// whether anything is uncommitted or untracked.
pub(crate) struct IgnoredLeftovers {
    pub(crate) dirty: bool,
    pub(crate) disposable: Vec<(String, DisposableRule)>,
    pub(crate) retained: Vec<String>,
    /// Configured entries that were ignored as malformed.
    pub(crate) rejected_entries: Vec<String>,
}

/// `None` when git cannot report the worktree's status.
pub(crate) fn ignored_leftovers(
    repo_root: &Path,
    worktree_path: &Path,
    git_bin: &str,
) -> Option<IgnoredLeftovers> {
    let (rules, rejected) = configured_rules(repo_root, worktree_path);
    let out = Command::new(git_bin)
        .arg("-C")
        .arg(worktree_path)
        .args([
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignored",
        ])
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let mut leftovers = IgnoredLeftovers {
        dirty: false,
        disposable: Vec::new(),
        retained: Vec::new(),
        rejected_entries: rejected,
    };
    for line in String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.is_empty())
    {
        match line.strip_prefix("!! ") {
            None => leftovers.dirty = true,
            Some(path) => match disposable_rule(worktree_path, path, &rules) {
                Some(rule) => leftovers.disposable.push((path.to_string(), rule)),
                None => leftovers.retained.push(path.to_string()),
            },
        }
    }
    Some(leftovers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn tmp_dir(label: &str) -> crate::test_temp_root::TempRoot {
        crate::test_temp_root::TempRoot::new(&format!("rally-runwt-{label}"))
    }

    fn git_available() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    fn init_test_repo(root: &Path) {
        use crate::test_git_fixture::fixture_git;
        fixture_git(root, &["init", "-q", "-b", "main"]);
        fixture_git(root, &["commit", "--allow-empty", "-m", "initial"]);
    }

    #[test]
    fn worktrees_root_lives_under_dot_rally() {
        let repo = tmp_dir("layout");
        let got = worktrees_root(&repo);
        assert_eq!(got, repo.join(".rally").join("worktrees"));
    }

    #[test]
    fn planned_branch_name_uses_rally_prefix() {
        assert_eq!(
            planned_branch_name("claude-reviewer-01"),
            "rally/claude-reviewer-01"
        );
    }

    #[test]
    fn sanitize_replaces_unsafe_chars() {
        assert_eq!(sanitize_session_id("ab cd/ef"), "ab-cd-ef");
        assert_eq!(sanitize_session_id("claude_01.test"), "claude_01.test");
    }

    #[test]
    fn provision_creates_linked_worktree_on_new_branch() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = tmp_dir("provision-creates");
        init_test_repo(&repo);
        let pw = provision(&repo, "claude-reviewer-01", "git").expect("provision");
        assert!(pw.path.exists(), "worktree dir must exist");
        assert!(
            pw.path.join(".git").exists(),
            "worktree must carry a .git pointer"
        );
        assert_eq!(pw.branch, "rally/claude-reviewer-01");

        // The worktree's HEAD must be the new branch.
        let head = git_output(&pw.path, "git", &["symbolic-ref", "--short", "HEAD"])
            .expect("symbolic-ref");
        assert_eq!(head.trim(), "rally/claude-reviewer-01");
    }

    #[test]
    fn provision_fails_when_path_exists() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = tmp_dir("provision-clobber");
        init_test_repo(&repo);
        // Pre-populate the would-be worktree path so provision() must refuse.
        let path = planned_worktree_path(&repo, "claude-reviewer-01");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("placeholder"), b"x").unwrap();

        let err = provision(&repo, "claude-reviewer-01", "git").expect_err("must refuse clobber");
        assert!(
            err.to_string().contains("already exists"),
            "expected refusal message; got: {err}"
        );
    }

    #[test]
    fn cleanup_removes_empty_worktree_and_branch() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = tmp_dir("cleanup-empty");
        init_test_repo(&repo);
        let pw = provision(&repo, "claude-reviewer-01", "git").expect("provision");
        let outcome = cleanup(&repo, &pw.path, &pw.branch, "git");

        assert!(outcome.worktree_removed);
        assert!(outcome.branch_deleted);
        assert!(outcome.bundle_path.is_none(), "no bundle for empty branch");
        assert!(!pw.path.exists(), "worktree dir must be gone after cleanup");
        // Branch must no longer be present.
        let exists = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["rev-parse", "--verify", "--quiet", &pw.branch])
            .output()
            .unwrap();
        assert!(
            !exists.status.success(),
            "branch should be deleted after cleanup of empty branch"
        );
    }

    #[test]
    fn cleanup_retains_clean_unmerged_worktree_and_branch() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = tmp_dir("cleanup-unmerged");
        init_test_repo(&repo);
        let pw = provision(&repo, "claude-reviewer-01", "git").expect("provision");

        // Add a commit on the per-agent branch to make it unmerged.
        fs::write(pw.path.join("note.txt"), b"work in progress").unwrap();
        crate::test_git_fixture::fixture_git(&pw.path, &["add", "note.txt"]);
        crate::test_git_fixture::fixture_git(&pw.path, &["commit", "-m", "wip"]);

        let outcome = cleanup(&repo, &pw.path, &pw.branch, "git");

        assert!(!outcome.worktree_removed);
        assert!(
            !outcome.branch_deleted,
            "unmerged branch must be retained, not deleted"
        );
        assert!(
            outcome.bundle_path.is_none(),
            "retained checkout needs no bundle"
        );
        assert!(pw.path.exists(), "unmerged checkout must remain available");

        // Branch must still be present.
        let exists = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["rev-parse", "--verify", "--quiet", &pw.branch])
            .output()
            .unwrap();
        assert!(
            exists.status.success(),
            "unmerged branch should still be present after cleanup"
        );
    }

    /// Merged worktree whose ignored content is laid out by `setup`.
    fn cleanup_with_ignored(
        name: &str,
        tracked_cargo: bool,
        setup: impl FnOnce(&Path),
    ) -> (crate::test_temp_root::TempRoot, CleanupOutcome, PathBuf) {
        let repo = tmp_dir(name);
        init_test_repo(&repo);
        fs::write(repo.join(".gitignore"), b"target/\nmemory/\n").unwrap();
        let mut add = vec!["add", ".gitignore"];
        if tracked_cargo {
            fs::write(repo.join("Cargo.toml"), b"[package]\nname = \"x\"\n").unwrap();
            add.push("Cargo.toml");
        }
        crate::test_git_fixture::fixture_git(&repo, &add);
        crate::test_git_fixture::fixture_git(&repo, &["commit", "-m", "fixture"]);
        let pw = provision(&repo, &format!("{name}-01"), "git").expect("provision");
        setup(&pw.path);
        let outcome = cleanup(&repo, &pw.path, &pw.branch, "git");
        (repo, outcome, pw.path)
    }

    #[test]
    fn cleanup_removes_worktree_holding_only_regenerable_build_output() {
        if !git_available() {
            return;
        }
        let (_repo, outcome, path) = cleanup_with_ignored("cleanup-build-out", true, |wt| {
            fs::create_dir_all(wt.join("target/debug")).unwrap();
            fs::write(wt.join("target/debug/app"), b"binary").unwrap();
        });
        assert!(
            outcome.worktree_removed,
            "build output alone must not retain: {:?}",
            outcome.warnings
        );
        assert!(!path.exists());
    }

    #[test]
    fn cleanup_retains_target_dir_without_cargo_manifest() {
        if !git_available() {
            return;
        }
        let (_repo, outcome, path) = cleanup_with_ignored("cleanup-bare-target", false, |wt| {
            fs::create_dir_all(wt.join("target")).unwrap();
            fs::write(wt.join("target/notes.md"), b"not build output").unwrap();
        });
        assert!(!outcome.worktree_removed);
        assert_eq!(outcome.reason, "ignored_files");
        assert!(path.join("target/notes.md").exists());
    }

    #[test]
    fn cleanup_retains_build_output_mixed_with_agent_memory_and_lists_only_memory() {
        if !git_available() {
            return;
        }
        let (_repo, outcome, path) = cleanup_with_ignored("cleanup-mixed", true, |wt| {
            fs::create_dir_all(wt.join("target")).unwrap();
            fs::write(wt.join("target/out"), b"binary").unwrap();
            fs::create_dir_all(wt.join("memory")).unwrap();
            fs::write(wt.join("memory/notes.md"), b"agent memory").unwrap();
        });
        assert!(!outcome.worktree_removed);
        assert_eq!(outcome.reason, "ignored_files");
        assert!(path.join("memory/notes.md").exists());
        let warning = outcome
            .warnings
            .iter()
            .find(|w| w.contains("for review"))
            .unwrap();
        assert!(
            warning.contains("memory/") && !warning.contains("target/"),
            "{warning}"
        );
    }

    /// AGEN-RUN-m71b1z15atdm1w4xdvkzq: every finished task session left its
    /// worktree because hooks write these per-session markers into it. Real
    /// evidence from the 2026-11-09 room: four such paths retained each tree.
    fn plant_session_bookkeeping(wt: &Path) {
        fs::create_dir_all(wt.join(".rally/.hook-seen")).unwrap();
        for marker in ["s1.after-write.seen", "s1.idle.seen", "native-probe.x.seen"] {
            fs::write(wt.join(".rally/.hook-seen").join(marker), b"").unwrap();
        }
        fs::create_dir_all(wt.join(".bookmark/sessions/s1")).unwrap();
        fs::write(
            wt.join(".bookmark/sessions/s1/state.json"),
            br#"{"compaction_count":1}"#,
        )
        .unwrap();
    }

    fn cleanup_with_bookkeeping_ignore(
        name: &str,
        setup: impl FnOnce(&Path),
    ) -> (
        crate::test_temp_root::TempRoot,
        CleanupOutcome,
        ProvisionedWorktree,
    ) {
        let repo = tmp_dir(name);
        init_test_repo(&repo);
        fs::write(repo.join(".gitignore"), b".rally/\n.bookmark/\n").unwrap();
        crate::test_git_fixture::fixture_git(&repo, &["add", ".gitignore"]);
        crate::test_git_fixture::fixture_git(&repo, &["commit", "-m", "ignore"]);
        let pw = provision(&repo, &format!("{name}-01"), "git").expect("provision");
        setup(&pw.path);
        let outcome = cleanup(&repo, &pw.path, &pw.branch, "git");
        (repo, outcome, pw)
    }

    #[test]
    fn cleanup_removes_merged_worktree_holding_only_session_bookkeeping() {
        if !git_available() {
            return;
        }
        let (_repo, outcome, pw) =
            cleanup_with_bookkeeping_ignore("cleanup-bookkeeping", plant_session_bookkeeping);
        assert!(
            outcome.worktree_removed,
            "finished-session bookkeeping alone must not retain: {:?}",
            outcome.warnings
        );
        assert!(outcome.branch_deleted);
        assert!(!pw.path.exists());
    }

    #[test]
    fn cleanup_retains_unmerged_worktree_even_with_only_session_bookkeeping() {
        if !git_available() {
            return;
        }
        let (repo, outcome, pw) =
            cleanup_with_bookkeeping_ignore("cleanup-bookkeeping-unmerged", |wt| {
                plant_session_bookkeeping(wt);
                fs::write(wt.join("work.txt"), b"agent work").unwrap();
                crate::test_git_fixture::fixture_git(wt, &["add", "work.txt"]);
                crate::test_git_fixture::fixture_git(wt, &["commit", "-m", "work"]);
            });
        assert!(!outcome.worktree_removed);
        assert_eq!(outcome.reason, "unmerged");
        assert!(pw.path.join("work.txt").exists());
        let warning = outcome.warnings.join("\n");
        assert!(
            warning.contains(&pw.branch) && warning.contains("rally worktree gc --apply"),
            "retention notice must name the branch and the removal command: {warning}"
        );
        let exists = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["rev-parse", "--verify", "--quiet", &pw.branch])
            .output()
            .unwrap();
        assert!(exists.status.success(), "unmerged branch must survive");
    }

    /// What a finished agent session leaves behind in every worktree on this
    /// host: Finder metadata, Python bytecode, Rally's hook-throttle stamp and
    /// Build Loop's cached routing verdict.
    fn plant_host_caches(wt: &Path) {
        fs::write(wt.join(".DS_Store"), b"finder").unwrap();
        fs::create_dir_all(wt.join("docs")).unwrap();
        fs::write(wt.join("docs/.DS_Store"), b"finder").unwrap();
        fs::create_dir_all(wt.join("tools/__pycache__")).unwrap();
        fs::write(wt.join("tools/__pycache__/a.cpython-314.pyc"), b"bytecode").unwrap();
        fs::write(wt.join("stray.pyc"), b"bytecode").unwrap();
        fs::create_dir_all(wt.join(".build-loop/rally-hook-throttle")).unwrap();
        fs::write(wt.join(".build-loop/rally-hook-throttle/s1.stamp"), b"").unwrap();
        fs::create_dir_all(wt.join(".build-loop/routing")).unwrap();
        fs::write(
            wt.join(".build-loop/routing/last-verdict.json"),
            br#"{"verdict":"build"}"#,
        )
        .unwrap();
    }

    fn cleanup_with_host_cache_ignore(
        name: &str,
        setup: impl FnOnce(&Path),
    ) -> (
        crate::test_temp_root::TempRoot,
        CleanupOutcome,
        ProvisionedWorktree,
    ) {
        let repo = tmp_dir(name);
        init_test_repo(&repo);
        fs::write(
            repo.join(".gitignore"),
            b".DS_Store\n__pycache__/\n*.pyc\n.build-loop/\n",
        )
        .unwrap();
        crate::test_git_fixture::fixture_git(&repo, &["add", ".gitignore"]);
        crate::test_git_fixture::fixture_git(&repo, &["commit", "-m", "ignore"]);
        let pw = provision(&repo, &format!("{name}-01"), "git").expect("provision");
        setup(&pw.path);
        let outcome = cleanup(&repo, &pw.path, &pw.branch, "git");
        (repo, outcome, pw)
    }

    /// Six merged worktrees (2.9 GiB) were retained on 2026-11-10 only because
    /// of these files; none of them holds anything a session cannot recreate.
    #[test]
    fn cleanup_removes_merged_worktree_holding_only_host_caches() {
        if !git_available() {
            return;
        }
        let (_repo, outcome, pw) =
            cleanup_with_host_cache_ignore("cleanup-host-caches", plant_host_caches);
        assert!(
            outcome.worktree_removed,
            "Finder metadata, bytecode and hook caches alone must not retain: {:?}",
            outcome.warnings
        );
        assert!(outcome.branch_deleted);
        assert!(!pw.path.exists());
    }

    /// Only the two named Build Loop files are disposable. Anything else under
    /// `.build-loop/` has held notes worth keeping and still retains.
    #[test]
    fn cleanup_retains_other_build_loop_state_beside_host_caches() {
        if !git_available() {
            return;
        }
        let (_repo, outcome, pw) =
            cleanup_with_host_cache_ignore("cleanup-host-caches-other", |wt| {
                plant_host_caches(wt);
                fs::write(wt.join(".build-loop/notes.md"), b"notes").unwrap();
                fs::write(wt.join(".build-loop/routing/other.json"), b"{}").unwrap();
                fs::write(wt.join(".build-loop/rally-hook-throttle/readme.txt"), b"x").unwrap();
                fs::create_dir_all(wt.join(".build-loop/rally-hook-throttle/nested")).unwrap();
                fs::write(
                    wt.join(".build-loop/rally-hook-throttle/nested/s.stamp"),
                    b"",
                )
                .unwrap();
            });
        assert!(!outcome.worktree_removed);
        assert_eq!(outcome.reason, "ignored_files");
        assert!(pw.path.join(".build-loop/notes.md").exists());
        let warning = outcome.warnings.join("\n");
        assert!(
            warning.contains("4 gitignored path(s)")
                && warning.contains(".build-loop/notes.md")
                && !warning.contains("last-verdict.json")
                && !warning.contains(".DS_Store")
                && !warning.contains(".pyc")
                && !warning.contains("s1.stamp"),
            "only the non-disposable paths are listed for review: {warning}"
        );
    }

    /// A merged worktree in a repo whose `.gitignore` and `.rally/config.json`
    /// the test chooses. `before_branch` runs in the main repo before the
    /// worktree is cut (to commit tracked files); `setup` runs in the worktree.
    fn cleanup_with(
        name: &str,
        gitignore: &str,
        config: Option<&str>,
        before_branch: impl FnOnce(&Path),
        setup: impl FnOnce(&Path),
    ) -> (
        crate::test_temp_root::TempRoot,
        CleanupOutcome,
        ProvisionedWorktree,
    ) {
        let repo = tmp_dir(name);
        init_test_repo(&repo);
        fs::write(repo.join(".gitignore"), gitignore).unwrap();
        crate::test_git_fixture::fixture_git(&repo, &["add", ".gitignore"]);
        crate::test_git_fixture::fixture_git(&repo, &["commit", "-m", "ignore"]);
        before_branch(&repo);
        if let Some(config) = config {
            fs::create_dir_all(repo.join(".rally")).unwrap();
            fs::write(repo.join(".rally/config.json"), config).unwrap();
        }
        let pw = provision(&repo, &format!("{name}-01"), "git").expect("provision");
        setup(&pw.path);
        let outcome = cleanup(&repo, &pw.path, &pw.branch, "git");
        (repo, outcome, pw)
    }

    const VENDOR_CONFIG: &str = r#"{"worktree_cleanup": {"disposable_paths": ["vendor/zed"]}}"#;

    fn plant_vendored_fetch(wt: &Path) {
        fs::create_dir_all(wt.join("vendor/zed/src")).unwrap();
        fs::write(wt.join("vendor/zed/src/lib.rs"), b"fetched").unwrap();
    }

    /// A repo can name its own regenerable paths (a vendored fetch). One
    /// merged worktree (2.08 GiB) was retained on 2026-11-10 only for these.
    #[test]
    fn cleanup_removes_merged_worktree_holding_only_a_configured_disposable_path() {
        if !git_available() {
            return;
        }
        let (_repo, outcome, pw) = cleanup_with(
            "cleanup-configured",
            ".rally/\nvendor/\n",
            Some(VENDOR_CONFIG),
            |_| {},
            plant_vendored_fetch,
        );
        assert!(outcome.worktree_removed, "{:?}", outcome.warnings);
        assert!(!pw.path.exists());

        // The same leftovers without the config entry still retain.
        let (_repo, outcome, pw) = cleanup_with(
            "cleanup-unconfigured",
            ".rally/\nvendor/\n",
            None,
            |_| {},
            plant_vendored_fetch,
        );
        assert!(!outcome.worktree_removed);
        assert_eq!(outcome.reason, "ignored_files");
        assert!(pw.path.join("vendor/zed/src/lib.rs").exists());

        // A listed path covers only itself and what is beneath it.
        let (_repo, outcome, _pw) = cleanup_with(
            "cleanup-configured-sibling",
            ".rally/\nvendor/\n",
            Some(VENDOR_CONFIG),
            |_| {},
            |wt| {
                plant_vendored_fetch(wt);
                fs::create_dir_all(wt.join("vendor/zed-notes")).unwrap();
                fs::write(wt.join("vendor/zed-notes/keep.md"), b"notes").unwrap();
            },
        );
        assert!(!outcome.worktree_removed);
        let warning = outcome.warnings.join("\n");
        assert!(
            warning.contains("vendor/zed-notes/keep.md") && !warning.contains("vendor/zed/src"),
            "{warning}"
        );
    }

    /// Entries are literal repo-relative paths. Anything else is ignored and
    /// reported, and never widens what cleanup may discard.
    #[test]
    fn malformed_configured_entries_are_rejected_and_reported() {
        for (entry, expected) in [
            ("vendor/zed", Some("vendor/zed")),
            ("  vendor/zed/  ", Some("vendor/zed")),
            ("a", Some("a")),
            ("", None),
            (".", None),
            ("./vendor", None),
            ("/abs/path", None),
            ("../outside", None),
            ("vendor/../../outside", None),
            ("vendor//zed", None),
            (".git", None),
            (".git/hooks", None),
            ("*.log", None),
            ("vendor/*", None),
            ("vendor/z?d", None),
            ("vendor/[a-z]", None),
            // Literal names that only look odd are fine.
            ("...", Some("...")),
            ("a/..b", Some("a/..b")),
            ("-x", Some("-x")),
            // Folders where agents keep notes and session state.
            (".rally", None),
            (".rally/notes", None),
            (".bookmark", None),
            (".bookmark/snapshots", None),
            (".build-loop", None),
            (".build-loop/routing", None),
            // git would quote these, so they could never match.
            ("my folder/cache", None),
            ("caf\u{e9}/cache", None),
            ("a\"b", None),
            ("tab\tname", None),
        ] {
            assert_eq!(
                valid_disposable_entry(entry).as_deref(),
                expected,
                "entry {entry:?}"
            );
        }
        if !git_available() {
            return;
        }
        let (repo, outcome, _pw) = cleanup_with(
            "cleanup-malformed-config",
            ".rally/\nvendor/\n",
            Some(
                r#"{"worktree_cleanup": {"disposable_paths": ["../outside", "/abs", "*", 7, "vendor/zed"]}}"#,
            ),
            |_| {},
            |wt| {
                plant_vendored_fetch(wt);
                fs::create_dir_all(wt.join("vendor/other")).unwrap();
                fs::write(wt.join("vendor/other/keep"), b"x").unwrap();
            },
        );
        assert!(!outcome.worktree_removed, "vendor/other is not listed");
        let warning = outcome.warnings.join("\n");
        for rejected in ["\"../outside\"", "\"/abs\"", "\"*\"", "\"7\""] {
            assert!(
                warning.contains(rejected),
                "{rejected} must be reported: {warning}"
            );
        }
        let (accepted, rejected) = crate::hooks_config::worktree_disposable_paths(&repo);
        assert_eq!(accepted, vec!["vendor/zed"]);
        assert_eq!(rejected.len(), 4);
        // The list is read from the repo it is given and nowhere else: a
        // folder with no `.rally/config.json` has none.
        let elsewhere = tmp_dir("cleanup-no-config");
        assert_eq!(
            crate::hooks_config::worktree_disposable_paths(&elsewhere),
            (Vec::new(), Vec::new())
        );
    }

    /// A listed path reached through a symlink could point outside the
    /// worktree: it is never disposable, at the entry or beneath it.
    #[test]
    fn a_configured_path_reached_through_a_symlink_is_not_disposable() {
        if !git_available() {
            return;
        }
        let outside = tmp_dir("cleanup-symlink-outside");
        fs::write(outside.join("precious"), b"not ours").unwrap();
        let target = outside.to_path_buf();

        // The listed path itself is a symlink.
        let link_target = target.clone();
        let (_repo, outcome, pw) = cleanup_with(
            "cleanup-symlink-entry",
            ".rally/\nvendor\n",
            Some(r#"{"worktree_cleanup": {"disposable_paths": ["vendor"]}}"#),
            |_| {},
            move |wt| std::os::unix::fs::symlink(&link_target, wt.join("vendor")).unwrap(),
        );
        assert!(!outcome.worktree_removed, "{:?}", outcome.warnings);
        assert_eq!(outcome.reason, "ignored_files");
        assert!(pw.path.join("vendor").exists());

        // A symlink beneath a listed folder.
        let link_target = target.clone();
        let (_repo, outcome, _pw) = cleanup_with(
            "cleanup-symlink-beneath",
            ".rally/\ncache/\n",
            Some(r#"{"worktree_cleanup": {"disposable_paths": ["cache"]}}"#),
            |_| {},
            move |wt| {
                fs::create_dir_all(wt.join("cache")).unwrap();
                fs::write(wt.join("cache/plain"), b"x").unwrap();
                std::os::unix::fs::symlink(&link_target, wt.join("cache/link")).unwrap();
            },
        );
        assert!(!outcome.worktree_removed, "{:?}", outcome.warnings);
        let warning = outcome.warnings.join("\n");
        assert!(
            warning.contains("cache/link") && !warning.contains("cache/plain"),
            "{warning}"
        );
        assert!(
            outside.join("precious").exists(),
            "nothing outside the worktree is touched"
        );
    }

    /// A nested clone can hold commits that exist nowhere else: neither a
    /// configured path nor a cache tag makes it disposable.
    #[test]
    fn a_nested_repository_is_never_disposable() {
        if !git_available() {
            return;
        }
        let (_repo, outcome, pw) = cleanup_with(
            "cleanup-nested-repo",
            ".rally/\nvendor/\n",
            Some(VENDOR_CONFIG),
            |_| {},
            |wt| {
                fs::create_dir_all(wt.join("vendor/zed")).unwrap();
                init_test_repo(&wt.join("vendor/zed"));
                fs::write(
                    wt.join("vendor/zed/CACHEDIR.TAG"),
                    "Signature: 8a477f597d28d172789f06886806bc55\n",
                )
                .unwrap();
            },
        );
        assert!(!outcome.worktree_removed, "{:?}", outcome.warnings);
        assert_eq!(outcome.reason, "ignored_files");
        assert!(pw.path.join("vendor/zed/.git").exists());
    }

    /// The configured list comes from the main repository. A caller that
    /// passes the worktree itself as the repository gets no configured rules.
    #[test]
    fn a_worktree_cannot_authorise_its_own_deletion() {
        let worktree = tmp_dir("cleanup-self-config");
        fs::create_dir_all(worktree.join(".rally")).unwrap();
        fs::write(worktree.join(".rally/config.json"), VENDOR_CONFIG).unwrap();
        let (rules, rejected) = configured_rules(&worktree, &worktree);
        assert!(rules.configured.is_empty() && rejected.is_empty());
        let (rules, _) = configured_rules(&worktree.join(".rally"), &worktree);
        assert!(rules.configured.is_empty());
        // The same file read as a separate main repository is honoured.
        let other = tmp_dir("cleanup-self-config-wt");
        let (rules, _) = configured_rules(&worktree, &other);
        assert_eq!(rules.configured, vec!["vendor/zed"]);
    }

    /// Only gitignored leftovers are ever disposable. A tracked file under a
    /// listed path that has uncommitted changes keeps the worktree.
    #[test]
    fn a_tracked_file_under_a_configured_path_is_never_treated_as_disposable() {
        if !git_available() {
            return;
        }
        let commit_tracked = |repo: &Path| {
            fs::create_dir_all(repo.join("vendor/zed")).unwrap();
            fs::write(repo.join("vendor/zed/pinned.txt"), b"v1").unwrap();
            crate::test_git_fixture::fixture_git(repo, &["add", "-f", "vendor/zed/pinned.txt"]);
            crate::test_git_fixture::fixture_git(repo, &["commit", "-m", "pin"]);
        };
        let (_repo, outcome, pw) = cleanup_with(
            "cleanup-configured-tracked",
            ".rally/\nvendor/\n",
            Some(VENDOR_CONFIG),
            commit_tracked,
            |wt| {
                plant_vendored_fetch(wt);
                fs::write(wt.join("vendor/zed/pinned.txt"), b"edited, not committed").unwrap();
            },
        );
        assert!(!outcome.worktree_removed, "{:?}", outcome.warnings);
        assert_eq!(
            outcome.dirty,
            Some(true),
            "an edited tracked file is uncommitted work"
        );
        assert_eq!(
            fs::read(pw.path.join("vendor/zed/pinned.txt")).unwrap(),
            b"edited, not committed"
        );
    }

    /// A folder carrying a valid `CACHEDIR.TAG` is a cache by the published
    /// convention (pytest's `.pytest_cache`, Cargo's `target`).
    #[test]
    fn a_tagged_cache_folder_is_disposable_and_an_untagged_one_is_not() {
        if !git_available() {
            return;
        }
        let tag = "Signature: 8a477f597d28d172789f06886806bc55\n# cache\n";
        let plant = |wt: &Path, tag_text: &str| {
            fs::create_dir_all(wt.join("tools/.pytest_cache/v/cache")).unwrap();
            fs::write(wt.join("tools/.pytest_cache/CACHEDIR.TAG"), tag_text).unwrap();
            fs::write(wt.join("tools/.pytest_cache/v/cache/lastfailed"), b"{}").unwrap();
        };
        let (_repo, outcome, _pw) = cleanup_with(
            "cleanup-cachedir",
            ".rally/\n.pytest_cache/\n",
            None,
            |_| {},
            |wt| plant(wt, tag),
        );
        assert!(outcome.worktree_removed, "{:?}", outcome.warnings);

        // The right file name with the wrong first line is not a cache tag.
        let (_repo, outcome, _pw) = cleanup_with(
            "cleanup-cachedir-bad",
            ".rally/\n.pytest_cache/\n",
            None,
            |_| {},
            |wt| plant(wt, "Signature: something else\n"),
        );
        assert!(!outcome.worktree_removed);
        assert_eq!(outcome.reason, "ignored_files");

        // Only a plain file counts as a tag: a symlink to a valid tag does not.
        let outside = tmp_dir("cleanup-cachedir-outside");
        fs::write(outside.join("real-tag"), tag).unwrap();
        let link_to = outside.join("real-tag");
        let (_repo, outcome, _pw) = cleanup_with(
            "cleanup-cachedir-symlink-tag",
            ".rally/\n.pytest_cache/\n",
            None,
            |_| {},
            move |wt| {
                fs::create_dir_all(wt.join(".pytest_cache")).unwrap();
                fs::write(wt.join(".pytest_cache/data"), b"x").unwrap();
                std::os::unix::fs::symlink(&link_to, wt.join(".pytest_cache/CACHEDIR.TAG"))
                    .unwrap();
            },
        );
        assert!(!outcome.worktree_removed, "a symlinked tag is not a tag");

        // A folder named like the tag does not count either.
        let (_repo, outcome, _pw) = cleanup_with(
            "cleanup-cachedir-dir-tag",
            ".rally/\n.pytest_cache/\n",
            None,
            |_| {},
            |wt| {
                fs::create_dir_all(wt.join(".pytest_cache/CACHEDIR.TAG")).unwrap();
                fs::write(wt.join(".pytest_cache/data"), b"x").unwrap();
            },
        );
        assert!(!outcome.worktree_removed, "a folder is not a tag");

        // A large tag file is accepted from its first bytes alone.
        let (_repo, outcome, _pw) = cleanup_with(
            "cleanup-cachedir-large-tag",
            ".rally/\n.pytest_cache/\n",
            None,
            |_| {},
            |wt| {
                fs::create_dir_all(wt.join(".pytest_cache")).unwrap();
                let mut body = tag.as_bytes().to_vec();
                body.resize(4 * 1024 * 1024, b'#');
                fs::write(wt.join(".pytest_cache/CACHEDIR.TAG"), body).unwrap();
                fs::write(wt.join(".pytest_cache/data"), b"x").unwrap();
            },
        );
        assert!(outcome.worktree_removed, "{:?}", outcome.warnings);

        // A tag in a folder covers everything beneath it, as the convention says.
        let (_repo, outcome, _pw) = cleanup_with(
            "cleanup-cachedir-deep",
            ".rally/\ncache/\n",
            None,
            |_| {},
            |wt| {
                fs::create_dir_all(wt.join("cache/a/b/c")).unwrap();
                fs::write(wt.join("cache/CACHEDIR.TAG"), tag).unwrap();
                fs::write(wt.join("cache/a/b/c/blob"), b"x").unwrap();
            },
        );
        assert!(outcome.worktree_removed, "{:?}", outcome.warnings);

        // A tag at the worktree root must not make every ignored file disposable.
        let (_repo, outcome, pw) = cleanup_with(
            "cleanup-cachedir-root",
            ".rally/\nCACHEDIR.TAG\nmemory/\n",
            None,
            |_| {},
            |wt| {
                fs::write(wt.join("CACHEDIR.TAG"), tag).unwrap();
                fs::create_dir_all(wt.join("memory")).unwrap();
                fs::write(wt.join("memory/notes.md"), b"keep").unwrap();
            },
        );
        assert!(!outcome.worktree_removed);
        assert!(pw.path.join("memory/notes.md").exists());
    }

    #[test]
    fn disposable_ignored_paths_are_exact() {
        let wt = Path::new("/nonexistent-worktree");
        for path in [
            ".DS_Store",
            "docs/deep/.DS_Store",
            "tools/__pycache__/",
            "tools/__pycache__/a.cpython-314.pyc",
            "a/b/__pycache__/sub/x.txt",
            "stray.pyc",
            ".build-loop/rally-hook-throttle/01a1afdd.stamp",
            ".build-loop/routing/last-verdict.json",
        ] {
            assert!(
                is_disposable_ignored(wt, path, &DisposableRules::default()),
                "{path} is disposable"
            );
        }
        for path in [
            ".DS_Store/",
            ".DS_Store.bak",
            "__pycache__x/notes.md",
            "notes.pyc.md",
            "pyc",
            ".build-loop/",
            ".build-loop/notes.md",
            ".build-loop/routing/",
            ".build-loop/routing/other.json",
            ".build-loop/routing/last-verdict.json/x",
            ".build-loop/rally-hook-throttle/readme.txt",
            ".build-loop/rally-hook-throttle/nested/s.stamp",
            ".build-loop/rally-hook-throttle/.stamp/",
            "sub/.build-loop/routing/last-verdict.json",
            ".env",
            "memory/notes.md",
        ] {
            assert!(
                !is_disposable_ignored(wt, path, &DisposableRules::default()),
                "{path} must still retain the worktree"
            );
        }
    }

    #[test]
    fn cleanup_retains_other_rally_and_bookmark_state_beside_bookkeeping() {
        if !git_available() {
            return;
        }
        let (_repo, outcome, pw) =
            cleanup_with_bookkeeping_ignore("cleanup-bookkeeping-other", |wt| {
                plant_session_bookkeeping(wt);
                fs::create_dir_all(wt.join(".bookmark/snapshots")).unwrap();
                fs::write(wt.join(".bookmark/snapshots/s1.md"), b"context").unwrap();
                fs::create_dir_all(wt.join(".rally/.hook-seen/nested")).unwrap();
                fs::write(wt.join(".rally/.hook-seen/nested/x"), b"").unwrap();
                fs::write(wt.join(".rally/notes.md"), b"notes").unwrap();
            });
        assert!(!outcome.worktree_removed);
        assert_eq!(outcome.reason, "ignored_files");
        assert!(pw.path.join(".bookmark/snapshots/s1.md").exists());
        let warning = outcome.warnings.join("\n");
        assert!(
            warning.contains("3 gitignored path(s)")
                && warning.contains(".bookmark/snapshots/s1.md")
                && !warning.contains("state.json")
                && !warning.contains("idle.seen"),
            "only the non-disposable paths are listed for review: {warning}"
        );
    }

    #[test]
    fn cleanup_retains_worktree_holding_gitignored_files() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = tmp_dir("cleanup-ignored");
        init_test_repo(&repo);
        fs::write(repo.join(".gitignore"), b".env\nmemory/\n").unwrap();
        crate::test_git_fixture::fixture_git(&repo, &["add", ".gitignore"]);
        crate::test_git_fixture::fixture_git(&repo, &["commit", "-m", "ignore rules"]);
        let pw = provision(&repo, "ignored-worker-01", "git").expect("provision");

        // Merged (empty) branch and a porcelain-clean tree: the only thing
        // standing between this worktree and removal is its ignored files.
        fs::write(pw.path.join(".env"), b"SECRET=1").unwrap();
        fs::create_dir_all(pw.path.join("memory")).unwrap();
        fs::write(pw.path.join("memory/notes.md"), b"agent memory").unwrap();
        let outcome = cleanup(&repo, &pw.path, &pw.branch, "git");

        assert!(!outcome.worktree_removed);
        assert!(!outcome.branch_deleted);
        assert_eq!(outcome.reason, "ignored_files");
        assert_eq!(fs::read(pw.path.join(".env")).unwrap(), b"SECRET=1");
        assert_eq!(
            fs::read(pw.path.join("memory/notes.md")).unwrap(),
            b"agent memory"
        );
        assert!(
            outcome.warnings.iter().any(|w| w.contains(".env")),
            "warning must list ignored paths for review: {:?}",
            outcome.warnings
        );
    }

    #[test]
    fn cleanup_retains_dirty_worktree_and_uncommitted_files() {
        if !git_available() {
            eprintln!("skipping: git not on PATH");
            return;
        }
        let repo = tmp_dir("cleanup-dirty");
        init_test_repo(&repo);
        fs::write(repo.join("tracked.txt"), b"base").unwrap();
        crate::test_git_fixture::fixture_git(&repo, &["add", "tracked.txt"]);
        crate::test_git_fixture::fixture_git(&repo, &["commit", "-m", "tracked base"]);
        let pw = provision(&repo, "dirty-worker-01", "git").expect("provision");

        fs::write(pw.path.join("tracked.txt"), b"modified").unwrap();
        fs::write(pw.path.join("untracked.txt"), b"uncommitted").unwrap();
        let outcome = cleanup(&repo, &pw.path, &pw.branch, "git");

        assert!(!outcome.worktree_removed);
        assert!(!outcome.branch_deleted);
        assert!(pw.path.exists(), "dirty worktree must remain recoverable");
        assert_eq!(fs::read(pw.path.join("tracked.txt")).unwrap(), b"modified");
        assert_eq!(
            fs::read(pw.path.join("untracked.txt")).unwrap(),
            b"uncommitted"
        );
        assert!(
            outcome
                .warnings
                .iter()
                .any(|warning| warning.contains(pw.path.to_string_lossy().as_ref())),
            "warning must include recovery path: {:?}",
            outcome.warnings
        );

        // Return the fixture to a clean state so the test can remove it.
        fs::write(pw.path.join("tracked.txt"), b"base").unwrap();
        fs::remove_file(pw.path.join("untracked.txt")).unwrap();
        let final_cleanup = cleanup(&repo, &pw.path, &pw.branch, "git");
        assert!(final_cleanup.worktree_removed);
    }
}
