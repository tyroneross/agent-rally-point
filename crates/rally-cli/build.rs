// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Build script for rally-cli.
//!
//! Emits `RALLY_BUILD_ID` =
//! `<CARGO_PKG_VERSION>+<git-short-hash>[-dirty.<fingerprint>][.debug]`, so
//! builds of different source or profile never share an id.
//! Falls back to `<version>+nogit` when git is unavailable or the working
//! tree is not a git repo. Never panics — a degraded stamp is still useful.
//!
//! Worktree-safe rebuild triggers: a LINKED worktree's `.git` is a file (not
//! a directory) pointing at `<common-dir>/worktrees/<name>`, so `HEAD` and
//! the index live in that per-worktree gitdir while `packed-refs` and the
//! branch's own ref file live in the COMMON dir shared across worktrees.
//! Hardcoding `.git/HEAD` / `.git/packed-refs` (the old approach) is simply
//! wrong from inside a worktree. We resolve every watched path via
//! `git rev-parse --git-path` / `--git-common-dir` instead, so the rebuild
//! trigger is correct from ANY worktree, not just a plain checkout.
//!
//! Dirty-suffix scoping: computed from `git status --porcelain`, but Rally's
//! OWN runtime coordination state is excluded (`.rally/`, `.build-loop/`,
//! `.wrangler/`) — a live coordination session (claims, ledger writes,
//! build-loop working-state) must never make every binary built in this
//! checkout report as `-dirty`; only build-relevant source changes should.
//!
//! Untracked files (`??` lines) are stricter: they count as dirty only when
//! the path is under a build-input location (`UNTRACKED_BUILD_INPUT_PREFIXES`).
//! An untracked file can reach the compiler only from a crate or vendor dir
//! or a cargo config. Anything else, including `docs/` and `skills/` files
//! that are `include_str!`'d, enters the build only through an edit to a
//! tracked source file, and that edit already counts. Untracked notes such
//! as `.designdoc/` or `docs/research/` therefore never add `-dirty`.
//!
//! `.agents/` is deliberately NOT excluded (f3, 2026-07-09): unlike the
//! three dirs above, `.agents/` is not exclusively Rally runtime scratch —
//! it also holds `.agents/plugins/marketplace.json`, a TRACKED, shipped
//! release manifest that gets version-bumped in real commits. Excluding
//! `.agents/` wholesale hid an uncommitted edit to that manifest from the
//! `-dirty` signal. If a genuine Rally-runtime-only subdirectory under
//! `.agents/` is added later, exclude that SPECIFIC subdir path here —
//! never the whole `.agents/` prefix.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let version = env!("CARGO_PKG_VERSION");

    // Best-effort: any watch path we fail to resolve is simply skipped. A
    // missed rebuild trigger just means a stale build id in a rare edge
    // case, never a build failure.
    for path in git_watch_paths() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    // An unstaged source edit changes none of the git paths above, so the
    // stamp stayed clean: on 2026-12-14 a release build of uncommitted source
    // reported `0.2.10+3a0b051`, the same id as a different installed binary.
    // Watching the build inputs makes Cargo recompute `-dirty` whenever the
    // code that reaches the compiler changes.
    for path in build_input_watch_paths() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    println!("cargo:rerun-if-changed=build.rs");

    let hash = git_short_hash().unwrap_or_else(|| "nogit".to_string());
    if hash == "nogit" {
        // Without git, none of the watch paths above resolved, so the only
        // trigger left was `build.rs` itself and a `+nogit` stamp was cached
        // for good: every later build, with git available again, reused it
        // (an installed binary reported `0.2.9+nogit` on 2026-11-09). Watching
        // a path that never exists makes Cargo run this script again on the
        // next build, so the stamp recovers as soon as git does.
        if let Some(out_dir) = std::env::var_os("OUT_DIR") {
            let never = PathBuf::from(out_dir).join("rally-build-id-retry-until-git-resolves");
            println!("cargo:rerun-if-changed={}", never.display());
        }
    }
    // Two builds of different uncommitted source used to share one
    // `+<hash>-dirty` id. The fingerprint separates them, and the same
    // source always yields the same id on any machine.
    let dirty_suffix = if hash != "nogit" && has_relevant_dirty_state() {
        format!(
            "-dirty.{}",
            dirty_fingerprint().unwrap_or_else(|| "unknown".to_string())
        )
    } else {
        String::new()
    };
    // A debug and a release build of one commit are different binaries.
    let debug_suffix = match std::env::var("PROFILE").as_deref() {
        Ok("release") => "",
        _ => ".debug",
    };

    let profile = if std::env::var_os("CARGO_FEATURE_EASY_TERMINAL").is_some() {
        ""
    } else {
        "-plain"
    };
    let build_id = format!("{version}{profile}+{hash}{dirty_suffix}{debug_suffix}");
    println!("cargo:rustc-env=RALLY_BUILD_ID={build_id}");
}

/// Rally runtime/coordination state that must never affect the build id.
/// Paths are repo-root-relative, matching `git status --porcelain` output.
/// `.agents/` is intentionally absent — see the module doc comment (f3).
const DIRTY_EXCLUDED_PREFIXES: [&str; 3] = [".rally/", ".build-loop/", ".wrangler/"];

/// Build inputs that can make an untracked file reach the compiler. Entries
/// ending in `/` match by prefix; the others (root files) match by equality.
/// Any other untracked path is only picked up through an edit to a tracked
/// source file (for example an `include_str!`'d doc), which already counts.
const UNTRACKED_BUILD_INPUT_PREFIXES: [&str; 6] = [
    "crates/",
    "vendor/",
    ".cargo/",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
];

/// Strip the surrounding double quotes git adds around paths with special
/// characters.
fn unquote(p: &str) -> &str {
    let p = p.trim();
    let p = p.strip_prefix('"').unwrap_or(p);
    p.strip_suffix('"').unwrap_or(p)
}

/// The git-internal paths whose change should trigger a rebuild: `HEAD`
/// (per-worktree), `packed-refs` (common dir), the index (per-worktree), and
/// the loose ref file HEAD's symbolic target points at (the branch tip), if
/// any. Resolution is best-effort — any step that fails is silently skipped.
fn git_watch_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();

    // `logs/HEAD` gains a line on every move of HEAD, including an amend or a
    // soft reset that rewrites only a branch ref.
    for name in ["HEAD", "packed-refs", "index", "logs/HEAD"] {
        if let Some(p) = git_path(name) {
            paths.push(p);
        }
    }
    if let (Some(common_dir), Some(target)) = (git_common_dir(), symbolic_head_target()) {
        paths.push(common_dir.join(target));
    }

    // Cargo reruns this script on every build while a watched path is
    // missing, for example a branch ref that lives only in `packed-refs`.
    paths.retain(|p| p.exists());
    paths
}

/// Existing paths under the repository root whose change can alter the build
/// id. Cargo watches a directory recursively. Missing entries are skipped,
/// since a path that never exists would rerun this script on every build. A
/// build input created later at a new top-level path is picked up at the next
/// commit or source edit.
fn build_input_watch_paths() -> Vec<PathBuf> {
    let Some(root) = run_git_trimmed(["rev-parse", "--show-toplevel"]).map(PathBuf::from) else {
        return Vec::new();
    };
    // Every tracked top-level entry counts toward `-dirty` unless it sits
    // under a Rally-runtime prefix, so watch the same set. That covers docs
    // compiled in with `include_str!` and the shipped plugin manifests.
    let tracked = Command::new("git")
        .current_dir(&root)
        .args(["ls-tree", "--name-only", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default();
    let mut names: Vec<String> = tracked
        .lines()
        .map(|line| unquote(line).to_string())
        .filter(|name| {
            !DIRTY_EXCLUDED_PREFIXES
                .iter()
                .any(|prefix| prefix.trim_end_matches('/') == name)
        })
        .collect();
    names.extend(
        UNTRACKED_BUILD_INPUT_PREFIXES
            .iter()
            .map(|entry| entry.trim_end_matches('/').to_string()),
    );
    names.sort();
    names.dedup();
    let mut paths = Vec::new();
    for name in names {
        // Host folders such as `.claude/` also hold untracked agent worktrees
        // and their build output. Watch only their tracked files, so a scan
        // stays small and unrelated runtime files never trigger a rerun.
        if name.starts_with('.') && root.join(&name).is_dir() {
            let listed = Command::new("git")
                .current_dir(&root)
                .args(["ls-files", "-z", "--", &name])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| out.stdout)
                .unwrap_or_default();
            paths.extend(
                listed
                    .split(|b| *b == 0)
                    .filter(|p| !p.is_empty())
                    .map(|p| root.join(String::from_utf8_lossy(p).as_ref())),
            );
        } else {
            paths.push(root.join(name));
        }
    }
    paths.retain(|path| path.exists());
    paths
}

/// `git rev-parse --git-path <arg>` — resolves to the correct absolute path
/// for the CURRENT worktree (per-worktree files like `HEAD`/`index`) or the
/// common dir (shared files like `packed-refs`), whichever `<arg>` actually
/// lives in. `None` on any failure.
fn git_path(arg: &str) -> Option<PathBuf> {
    run_git_trimmed(["rev-parse", "--git-path", arg]).map(PathBuf::from)
}

/// `git rev-parse --git-common-dir` — the dir shared across all worktrees,
/// where `refs/`, `packed-refs`, and object storage actually live.
fn git_common_dir() -> Option<PathBuf> {
    run_git_trimmed(["rev-parse", "--git-common-dir"]).map(PathBuf::from)
}

/// The ref HEAD currently points at (e.g. `refs/heads/main`), relative to
/// the common dir. `None` for a detached HEAD — nothing extra to watch, the
/// per-worktree `HEAD` file already covers that case directly.
fn symbolic_head_target() -> Option<PathBuf> {
    run_git_trimmed(["symbolic-ref", "-q", "HEAD"]).map(PathBuf::from)
}

/// `git rev-parse --short HEAD`.
fn git_short_hash() -> Option<String> {
    run_git_trimmed(["rev-parse", "--short", "HEAD"])
}

/// Whether the working tree has build-relevant uncommitted changes.
fn has_relevant_dirty_state() -> bool {
    let Some(porcelain) = run_git_raw(["status", "--porcelain"]) else {
        return false;
    };
    porcelain.lines().any(is_build_relevant_status_line)
}

/// Eight hex digits naming the uncommitted state that `-dirty` reports: the
/// tracked diff against HEAD outside the Rally-runtime prefixes, plus the path
/// and content hash of each untracked build input. Hashing goes through
/// `git hash-object --stdin`, which writes nothing to the object store.
fn dirty_fingerprint() -> Option<String> {
    use std::io::Write;
    let root = run_git_trimmed(["rev-parse", "--show-toplevel"])?;
    let bytes = |args: &[String]| -> Option<Vec<u8>> {
        let out = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    };
    let mut diff: Vec<String> = ["diff", "HEAD", "--binary", "--", "."]
        .iter()
        .map(|s| s.to_string())
        .collect();
    for prefix in DIRTY_EXCLUDED_PREFIXES {
        diff.push(format!(":(exclude){}", prefix.trim_end_matches('/')));
    }
    let mut state = bytes(&diff)?;
    let mut others: Vec<String> = ["ls-files", "--others", "--exclude-standard", "-z", "--"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    others.extend(
        UNTRACKED_BUILD_INPUT_PREFIXES
            .iter()
            .map(|p| p.trim_end_matches('/').to_string()),
    );
    for path in bytes(&others)?.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let name = String::from_utf8_lossy(path).to_string();
        let hash = bytes(&["hash-object".to_string(), "--".to_string(), name])?;
        state.extend_from_slice(path);
        state.push(0);
        state.extend_from_slice(&hash);
    }
    let mut child = Command::new("git")
        .current_dir(&root)
        .args(["hash-object", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(&state).ok()?;
    let out = child.wait_with_output().ok()?;
    let hex = String::from_utf8(out.stdout).ok()?;
    out.status
        .success()
        .then(|| hex.trim().chars().take(8).collect())
}

/// `git status --porcelain` lines look like `XY path` or, for renames,
/// `XY old -> new`. Untracked (`??`) lines count only under a build-input
/// prefix. Other lines count when they touch at least one path OUTSIDE the
/// excluded Rally-runtime prefixes (i.e. it should count toward `-dirty`).
fn is_build_relevant_status_line(line: &str) -> bool {
    // Byte offset 3 is the standard `XY ` status prefix; `.get` (not
    // indexing) keeps this panic-free even on a malformed/short line.
    let path = line.get(3..).unwrap_or("").trim();
    let candidates: Vec<&str> = match path.split_once(" -> ") {
        Some((old, new)) => vec![unquote(old), unquote(new)],
        None => vec![unquote(path)],
    };
    if line.get(..2) == Some("??") {
        return candidates.iter().any(|p| {
            UNTRACKED_BUILD_INPUT_PREFIXES.iter().any(|entry| {
                if entry.ends_with('/') {
                    p.starts_with(entry)
                } else {
                    p == entry
                }
            })
        });
    }
    !candidates.iter().all(|p| {
        DIRTY_EXCLUDED_PREFIXES
            .iter()
            .any(|prefix| p.starts_with(prefix))
    })
}

/// Run `git <args>`, returning trimmed stdout on success or `None` on any
/// failure (git not found, non-zero exit, empty/non-UTF8 output).
fn run_git_trimmed<I, S>(args: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let raw = run_git_raw(args)?;
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Run `git <args>`, returning raw (untrimmed) stdout on success or `None`
/// on failure. Untrimmed because line-oriented output (`status --porcelain`)
/// must preserve per-line structure.
fn run_git_raw<I, S>(args: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// f3 (2026-07-09) regression guard: `.agents/plugins/marketplace.json` is a
/// TRACKED, shipped release manifest — an edit to it must count as
/// build-relevant dirt, unlike genuine Rally-runtime scratch under
/// `.rally/`, `.build-loop/`, or `.wrangler/`.
///
/// NOTE: `cargo test` does not execute a crate's `build.rs` as a normal test
/// target (build scripts have no `[[test]]` entry and are not part of
/// `--lib`/`--bins` test discovery), so this module is exercised via
/// `rustc --test build.rs` directly rather than `cargo test -p rally-cli`.
/// It is kept here (rather than a separate `tests/` file) because
/// `is_build_relevant_status_line` and `DIRTY_EXCLUDED_PREFIXES` are private
/// to this file.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_marketplace_json_edit_is_build_relevant() {
        assert!(
            is_build_relevant_status_line(" M .agents/plugins/marketplace.json"),
            ".agents/plugins/marketplace.json is a tracked release manifest — \
             an edit to it must trigger -dirty, not be silently excluded"
        );
    }

    #[test]
    fn rally_runtime_state_is_excluded_from_dirty() {
        for line in [
            " M .rally/log/room.jsonl",
            " M .build-loop/working-state/current.json",
            " M .wrangler/state/foo.json",
        ] {
            assert!(
                !is_build_relevant_status_line(line),
                "Rally/build-loop/wrangler runtime scratch must stay excluded: {line}"
            );
        }
    }

    #[test]
    fn source_file_edit_is_build_relevant() {
        assert!(is_build_relevant_status_line(
            " M crates/rally-cli/src/lib.rs"
        ));
    }

    #[test]
    fn rename_counts_if_either_side_is_build_relevant() {
        // `git status --porcelain` rename lines: `XY old -> new`.
        assert!(is_build_relevant_status_line(
            "R  .rally/scratch.jsonl -> crates/rally-cli/src/new.rs"
        ));
        assert!(!is_build_relevant_status_line(
            "R  .rally/old.jsonl -> .rally/new.jsonl"
        ));
    }

    #[test]
    fn untracked_non_source_files_are_not_dirty() {
        let lines = [
            "?? .designdoc/",
            "?? .procedural/",
            "?? docs/research/2026-10-02-message-frame-and-ack.md",
        ];
        for line in lines {
            assert!(!is_build_relevant_status_line(line), "{line}");
        }
        let porcelain = lines.join("\n");
        assert!(!porcelain.lines().any(is_build_relevant_status_line));
    }

    #[test]
    fn untracked_build_inputs_are_dirty() {
        for line in [
            "?? crates/rally-cli/src/new.rs",
            "?? vendor/x/src/lib.rs",
            "?? Cargo.lock",
            "?? .cargo/config.toml",
        ] {
            assert!(is_build_relevant_status_line(line), "{line}");
        }
        assert!(!is_build_relevant_status_line("?? Cargo.toml.bak"));
    }

    #[test]
    fn tracked_edit_outside_build_inputs_still_dirty() {
        // Tracked and include_str!'d into the binary.
        assert!(is_build_relevant_status_line(
            " M docs/ANY-AGENT-ONBOARDING.md"
        ));
    }

    #[test]
    fn quoted_untracked_source_path_is_dirty() {
        assert!(is_build_relevant_status_line(
            "?? \"crates/rally-cli/src/a b.rs\""
        ));
    }
}
