//! Is the checkout behind its upstream branch for one file?
//!
//! `rally check before-write` asks this so an agent pulls before editing a file
//! that a peer on another machine already changed and pushed. Rally's claims only
//! see agents on this machine; the remote-tracking ref is the only shared record
//! of what the other machines did.
//!
//! Hot-path budget. The before-write hook runs on every edit, so the common case
//! must not start a process:
//!
//! 1. HEAD, the branch's upstream (from `.git/config`), and both commit ids are
//!    read straight from the git directory: loose ref files, then `packed-refs`.
//!    When HEAD and upstream name the same commit, the answer is "not behind"
//!    with no subprocess. That is the usual state.
//! 2. When they differ, the set of paths changed by `HEAD..upstream` is read from
//!    a cache file in the checkout's git directory, keyed by both commit ids.
//! 3. Only on a cache miss does one bounded `git log` run, and its result (or the
//!    fact that it ran out of time) is cached under the same key, so the next
//!    edit pays nothing until a commit or fetch moves either ref.
//!
//! Local refs only: nothing here fetches. Stale remote-tracking refs make silence
//! meaningless, so the age of the last fetch (`FETCH_HEAD` mtime) travels with a
//! positive answer.
//!
//! Every unsupported shape (detached HEAD, no upstream, reftable storage, a
//! symlinked or unreadable git directory, a git that fails) answers "nothing to
//! say", never an error: this is an advisory on a path that must not fail.

use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

/// Cap on commits walked. A checkout this far behind will be told "at least".
const MAX_COMMITS: usize = 2_000;
/// Cap on `git log` output; past this the result is treated as unknown.
const MAX_OUTPUT_BYTES: u64 = 8 << 20;
/// Cache file name inside the checkout's own git directory (per worktree).
const CACHE_FILE: &str = "rally-upstream-changes";
const CACHE_MAGIC: &str = "rally-upstream-changes/v1";
/// A timeout is remembered only when git had at least this long: a call whose
/// budget was squeezed by a slow hook start says nothing about git's speed.
const MIN_BUDGET_TO_REMEMBER_TIMEOUT: Duration = Duration::from_millis(200);
/// A remembered "unknown" is retried after this long, so one slow moment does
/// not silence the warning until the next fetch.
const UNKNOWN_RETRY_SECS: u64 = 600;

/// Same list the test fixture clears: a hook inherits these from git, and they
/// override `-C <dir>`.
const GIT_SCOPE_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_PREFIX",
    "GIT_OBJECT_DIRECTORY",
    "GIT_COMMON_DIR",
    "GIT_QUARANTINE_PATH",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CEILING_DIRECTORIES",
    "GIT_NAMESPACE",
];

/// Where to look and how long a cache miss may take.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Probe<'a> {
    /// Directory a relative `--path` is resolved against.
    pub(crate) base: &'a Path,
    /// Wall-clock allowance for the one `git log` a cache miss runs. Zero means
    /// "answer from refs and cache only".
    pub(crate) budget: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Drift {
    /// Upstream commits, absent from HEAD, that change the file.
    pub(crate) commits: usize,
    /// True when the walk hit `MAX_COMMITS`, so `commits` is a lower bound.
    pub(crate) at_least: bool,
    /// `origin/main`-style name, only when it is safe to print inside a command.
    pub(crate) upstream: Option<String>,
    /// The file's path relative to the checkout's top level, `/`-separated.
    pub(crate) repo_rel: String,
    /// Seconds since `FETCH_HEAD` was written; `None` when no fetch is recorded.
    pub(crate) fetch_age_secs: Option<i64>,
}

struct Checkout {
    top: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
}

/// The upstream commits this checkout lacks that change `path`, or `None` when
/// there are none or the question cannot be answered cheaply and safely.
pub(crate) fn behind_upstream(path: &str, probe: Probe<'_>) -> Option<Drift> {
    let rel = path.strip_prefix("file:").unwrap_or(path);
    if rel.is_empty() {
        return None;
    }
    let file = if Path::new(rel).is_absolute() {
        PathBuf::from(rel)
    } else {
        probe.base.join(rel)
    };
    let file = existing_prefix_canonical(&file)?;
    let checkout = find_checkout(&file)?;
    let repo_rel = relative_slash(&checkout.top, &file)?;

    let head = std::fs::read_to_string(checkout.git_dir.join("HEAD")).ok()?;
    let branch_ref = head.trim().strip_prefix("ref: ")?.trim();
    let branch = branch_ref.strip_prefix("refs/heads/")?;
    let config = std::fs::read_to_string(checkout.common_dir.join("config")).ok()?;
    let (remote, merge) = branch_upstream(&config, branch)?;
    let upstream_ref = if remote == "." {
        merge.clone()
    } else {
        format!(
            "refs/remotes/{remote}/{}",
            merge.strip_prefix("refs/heads/")?
        )
    };
    let head_oid = resolve_ref(&checkout, branch_ref)?;
    let upstream_oid = resolve_ref(&checkout, &upstream_ref)?;
    if head_oid == upstream_oid {
        return None;
    }

    let changes = match read_cache(&checkout.git_dir, &head_oid, &upstream_oid) {
        Some(cached) => cached,
        None => {
            let computed = changed_paths(&checkout.top, &head_oid, &upstream_oid, probe.budget)?;
            write_cache(&checkout.git_dir, &head_oid, &upstream_oid, &computed);
            computed
        }
    };
    let Changes::Known { truncated, counts } = changes else {
        return None;
    };
    let commits = counts
        .iter()
        .find(|(changed, _)| changed == &repo_rel)
        .map(|(_, count)| *count)?;
    if commits == 0 {
        return None;
    }
    let display = if remote == "." {
        merge
            .strip_prefix("refs/heads/")
            .unwrap_or(&merge)
            .to_string()
    } else {
        upstream_ref
            .strip_prefix("refs/remotes/")
            .unwrap_or(&upstream_ref)
            .to_string()
    };
    Some(Drift {
        commits,
        at_least: truncated,
        upstream: command_safe(&display).then_some(display),
        repo_rel,
        fetch_age_secs: fetch_age_secs(&checkout.common_dir),
    })
}

/// Canonical form of the longest existing prefix of `path`, with the missing
/// tail re-appended, so a file about to be created still resolves.
fn existing_prefix_canonical(path: &Path) -> Option<PathBuf> {
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = path;
    loop {
        if let Ok(found) = cursor.canonicalize() {
            let mut out = found;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return Some(out);
        }
        tail.push(cursor.file_name()?.to_os_string());
        cursor = cursor.parent()?;
    }
}

fn find_checkout(file: &Path) -> Option<Checkout> {
    let mut dir = file.parent()?.to_path_buf();
    loop {
        let dot_git = dir.join(".git");
        if let Ok(meta) = std::fs::symlink_metadata(&dot_git) {
            let git_dir = if meta.is_dir() {
                dot_git
            } else if meta.is_file() {
                let text = std::fs::read_to_string(&dot_git).ok()?;
                let raw = text.trim().strip_prefix("gitdir:")?.trim();
                let pointed = PathBuf::from(raw);
                if pointed.is_absolute() {
                    pointed
                } else {
                    dir.join(pointed)
                }
            } else {
                return None;
            };
            let common_dir = match std::fs::read_to_string(git_dir.join("commondir")) {
                Ok(text) => {
                    let pointed = PathBuf::from(text.trim());
                    if pointed.is_absolute() {
                        pointed
                    } else {
                        git_dir.join(pointed)
                    }
                }
                Err(_) => git_dir.clone(),
            };
            return Some(Checkout {
                top: dir,
                git_dir,
                common_dir,
            });
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn relative_slash(top: &Path, file: &Path) -> Option<String> {
    let top = top.canonicalize().ok()?;
    let rest = file.strip_prefix(&top).ok()?;
    let mut parts = Vec::new();
    for component in rest.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?.to_string()),
            _ => return None,
        }
    }
    (!parts.is_empty() && parts[0] != ".git").then(|| parts.join("/"))
}

/// `[branch "<name>"]` → (`remote`, `merge`). Last value wins, as in git. Only
/// the plain file is read: `include` directives are not followed, so an
/// upstream configured only through an include reads as "no upstream" (silence).
fn branch_upstream(config: &str, branch: &str) -> Option<(String, String)> {
    let mut in_section = false;
    let mut remote = None;
    let mut merge = None;
    for raw in config.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_section = section_is_branch(line, branch);
            continue;
        }
        if !in_section || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = config_value(value);
        match key.trim().to_ascii_lowercase().as_str() {
            "remote" => remote = Some(value),
            "merge" => merge = Some(value),
            _ => {}
        }
    }
    let remote = remote.filter(|value| ref_component_safe(value))?;
    let merge = merge.filter(|value| value.starts_with("refs/") && ref_path_safe(value))?;
    Some((remote, merge))
}

fn section_is_branch(header: &str, branch: &str) -> bool {
    let Some(inner) = header.strip_prefix('[').and_then(|s| s.split(']').next()) else {
        return false;
    };
    let Some((name, sub)) = inner.split_once(char::is_whitespace) else {
        return false;
    };
    name.eq_ignore_ascii_case("branch")
        && sub
            .trim()
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            == Some(branch)
}

fn config_value(raw: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    for ch in raw.trim().chars() {
        match ch {
            '"' => quoted = !quoted,
            '#' | ';' if !quoted => break,
            _ => out.push(ch),
        }
    }
    out.trim().to_string()
}

fn ref_component_safe(value: &str) -> bool {
    !value.is_empty()
        && value != ".."
        && !value.contains('/')
        && !value.chars().any(|c| c.is_control() || c == '\\')
}

fn ref_path_safe(value: &str) -> bool {
    !value.starts_with('/')
        && !value.chars().any(|c| c.is_control() || c == '\\')
        && value
            .split('/')
            .all(|part| !part.is_empty() && part != ".." && part != ".")
}

fn is_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.chars().all(|c| c.is_ascii_hexdigit())
}

/// Resolve a full ref name from loose files, then `packed-refs`. Branch and
/// remote-tracking refs live in the common directory for every worktree.
/// Reftable repositories are not read (answer: unknown, so silence).
fn resolve_ref(checkout: &Checkout, name: &str) -> Option<String> {
    if !ref_path_safe(name) || checkout.common_dir.join("reftable").is_dir() {
        return None;
    }
    let mut current = name.to_string();
    for _ in 0..5 {
        let loose = std::fs::read_to_string(checkout.common_dir.join(&current))
            .or_else(|_| std::fs::read_to_string(checkout.git_dir.join(&current)));
        match loose {
            Ok(text) => {
                let text = text.trim();
                if is_oid(text) {
                    return Some(text.to_ascii_lowercase());
                }
                let next = text.strip_prefix("ref:")?.trim();
                if !ref_path_safe(next) {
                    return None;
                }
                current = next.to_string();
            }
            Err(_) => return packed_ref(&checkout.common_dir, &current),
        }
    }
    None
}

fn packed_ref(common_dir: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(common_dir.join("packed-refs")).ok()?;
    text.lines()
        .filter(|line| !line.starts_with('#') && !line.starts_with('^'))
        .filter_map(|line| line.split_once(' '))
        .find(|(_, refname)| refname.trim() == name)
        .map(|(oid, _)| oid.to_ascii_lowercase())
        .filter(|oid| is_oid(oid))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Changes {
    /// `git log` could not finish in a full budget, or failed; stay silent for
    /// this ref pair for `UNKNOWN_RETRY_SECS` rather than paying the miss on
    /// every edit.
    Unknown,
    Known {
        truncated: bool,
        /// (path relative to top, upstream commits changing it).
        counts: Vec<(String, usize)>,
    },
}

fn changed_paths(top: &Path, head: &str, upstream: &str, budget: Duration) -> Option<Changes> {
    if budget.is_zero() {
        return None;
    }
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(top)
        .args([
            "--no-optional-locks",
            "-c",
            "core.quotepath=off",
            "-c",
            "diff.relative=false",
            "log",
            "--no-renames",
            "--no-show-signature",
            "--format=%x01",
            "--name-only",
        ])
        .arg(format!("--max-count={MAX_COMMITS}"))
        .arg(format!("{head}..{upstream}"))
        .arg("--")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for var in GIT_SCOPE_ENV {
        command.env_remove(var);
    }
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let result = stdout.take(MAX_OUTPUT_BYTES + 1).read_to_end(&mut buf);
        let _ = tx.send(result.map(|_| buf));
    });
    let output = match rx.recv_timeout(budget) {
        Ok(Ok(buf)) => buf,
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            return (budget >= MIN_BUDGET_TO_REMEMBER_TIMEOUT).then_some(Changes::Unknown);
        }
    };
    let status = child.wait().ok()?;
    if !status.success() || output.len() as u64 > MAX_OUTPUT_BYTES {
        return Some(Changes::Unknown);
    }
    Some(parse_log(&String::from_utf8_lossy(&output)))
}

fn parse_log(text: &str) -> Changes {
    let mut commits = 0usize;
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for line in text.lines() {
        if line == "\u{1}" {
            commits += 1;
        } else if !line.is_empty() {
            *counts.entry(line.to_string()).or_default() += 1;
        }
    }
    Changes::Known {
        truncated: commits >= MAX_COMMITS,
        counts: counts.into_iter().collect(),
    }
}

fn read_cache(git_dir: &Path, head: &str, upstream: &str) -> Option<Changes> {
    let text = std::fs::read_to_string(git_dir.join(CACHE_FILE)).ok()?;
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next()?.split(' ').collect();
    let [magic, cached_head, cached_up, state] = header.as_slice() else {
        return None;
    };
    if *magic != CACHE_MAGIC || *cached_head != head || *cached_up != upstream {
        return None;
    }
    let truncated = match *state {
        "complete" => false,
        "truncated" => true,
        other => {
            let since: u64 = other.strip_prefix("unknown@")?.parse().ok()?;
            let fresh = unix_now().saturating_sub(since) < UNKNOWN_RETRY_SECS;
            return fresh.then_some(Changes::Unknown);
        }
    };
    let counts = lines
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(count, path)| Some((path.to_string(), count.parse().ok()?)))
        .collect();
    Some(Changes::Known { truncated, counts })
}

/// Best effort: a read-only git directory (some sandboxes) just means every
/// edit on a diverged checkout pays the bounded miss.
fn write_cache(git_dir: &Path, head: &str, upstream: &str, changes: &Changes) {
    let mut body = String::new();
    let state = match changes {
        Changes::Unknown => format!("unknown@{}", unix_now()),
        Changes::Known {
            truncated: false, ..
        } => "complete".to_string(),
        Changes::Known {
            truncated: true, ..
        } => "truncated".to_string(),
    };
    body.push_str(&format!("{CACHE_MAGIC} {head} {upstream} {state}\n"));
    if let Changes::Known { counts, .. } = changes {
        for (path, count) in counts {
            if !path.contains('\n') {
                body.push_str(&format!("{count}\t{path}\n"));
            }
        }
    }
    let target = git_dir.join(CACHE_FILE);
    let temp = git_dir.join(format!("{CACHE_FILE}.{}.tmp", std::process::id()));
    if std::fs::write(&temp, body).is_ok() && std::fs::rename(&temp, &target).is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|age| age.as_secs())
        .unwrap_or_default()
}

fn fetch_age_secs(common_dir: &Path) -> Option<i64> {
    let modified = std::fs::metadata(common_dir.join("FETCH_HEAD"))
        .ok()?
        .modified()
        .ok()?;
    let age = SystemTime::now()
        .duration_since(modified)
        .unwrap_or_default();
    i64::try_from(age.as_secs()).ok()
}

/// A name printed inside a backtick command span must not be able to end it or
/// start shell syntax: a remote name comes from local config, which a cloned
/// repository's tooling can write.
fn command_safe(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value.len() <= 200
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::test_git_fixture::fixture_git;
    use crate::test_temp_root::TempRoot;

    /// A bare remote, the checkout under test (`work`), and a peer clone that
    /// pushes. `a.txt` and `b.txt` are committed and pushed from `work`.
    pub(crate) struct Remote {
        pub(crate) root: TempRoot,
    }

    impl Remote {
        pub(crate) fn work(&self) -> PathBuf {
            self.root.join("work")
        }
        fn peer(&self) -> PathBuf {
            self.root.join("peer")
        }

        pub(crate) fn new(label: &str) -> Self {
            let root = TempRoot::new(label);
            let remote = root.join("remote.git");
            std::fs::create_dir_all(&remote).unwrap();
            fixture_git(&remote, &["init", "-q", "--bare", "-b", "main"]);
            let work = root.join("work");
            std::fs::create_dir_all(&work).unwrap();
            fixture_git(&work, &["init", "-q", "-b", "main"]);
            std::fs::write(work.join("a.txt"), "a1\n").unwrap();
            std::fs::write(work.join("b.txt"), "b1\n").unwrap();
            fixture_git(&work, &["add", "a.txt", "b.txt"]);
            fixture_git(&work, &["commit", "-q", "-m", "seed"]);
            fixture_git(
                &work,
                &["remote", "add", "origin", remote.to_str().unwrap()],
            );
            fixture_git(&work, &["push", "-q", "-u", "origin", "main"]);
            let peer = root.join("peer");
            fixture_git(&root, &["clone", "-q", remote.to_str().unwrap(), "peer"]);
            let _ = peer;
            Self { root }
        }

        /// The peer changes `a.txt` twice and pushes; `work` fetches.
        pub(crate) fn peer_pushes_a_and_work_fetches(&self) {
            let peer = self.peer();
            for round in ["a2\n", "a3\n"] {
                std::fs::write(peer.join("a.txt"), round).unwrap();
                fixture_git(&peer, &["commit", "-q", "-am", "peer edit"]);
            }
            fixture_git(&peer, &["push", "-q", "origin", "main"]);
            fixture_git(&self.work(), &["fetch", "-q", "origin"]);
        }
    }

    fn probe(base: &Path) -> Probe<'_> {
        Probe {
            base,
            budget: Duration::from_secs(5),
        }
    }

    #[test]
    fn a_path_changed_upstream_and_missing_from_head_is_reported() {
        let fx = Remote::new("upstream-drift-behind");
        fx.peer_pushes_a_and_work_fetches();
        let work = fx.work();
        let drift = behind_upstream("a.txt", probe(&work)).expect("a.txt is behind");
        assert_eq!(drift.commits, 2);
        assert!(!drift.at_least);
        assert_eq!(drift.upstream.as_deref(), Some("origin/main"));
        assert_eq!(drift.repo_rel, "a.txt");
        assert!(
            drift.fetch_age_secs.is_some(),
            "a fetch ran, so FETCH_HEAD exists"
        );
        // The `file:` scope form and an absolute path resolve the same file.
        assert_eq!(
            behind_upstream("file:a.txt", probe(&work)),
            Some(drift.clone())
        );
        let absolute = work.join("a.txt");
        assert_eq!(
            behind_upstream(absolute.to_str().unwrap(), probe(Path::new("/"))),
            Some(drift)
        );
        // The second call is answered from the cache, without git.
        let cache = std::fs::read_to_string(work.join(".git").join(CACHE_FILE)).unwrap();
        assert!(cache.starts_with(CACHE_MAGIC), "{cache}");
        let cached_only = Probe {
            base: &work,
            budget: Duration::ZERO,
        };
        assert_eq!(
            behind_upstream("a.txt", cached_only).map(|d| d.commits),
            Some(2)
        );
    }

    #[test]
    fn a_path_unchanged_upstream_is_silent() {
        let fx = Remote::new("upstream-drift-unchanged");
        fx.peer_pushes_a_and_work_fetches();
        assert_eq!(behind_upstream("b.txt", probe(&fx.work())), None);
        assert_eq!(behind_upstream("new/file.txt", probe(&fx.work())), None);
    }

    #[test]
    fn a_branch_without_upstream_is_silent() {
        let fx = Remote::new("upstream-drift-no-upstream");
        fx.peer_pushes_a_and_work_fetches();
        fixture_git(&fx.work(), &["switch", "-q", "-c", "local-only"]);
        assert_eq!(behind_upstream("a.txt", probe(&fx.work())), None);
    }

    #[test]
    fn a_path_outside_any_git_repo_is_silent() {
        let root = TempRoot::new("upstream-drift-no-git");
        std::fs::write(root.join("a.txt"), "x").unwrap();
        assert_eq!(behind_upstream("a.txt", probe(&root)), None);
    }

    #[test]
    fn a_linked_worktree_reads_refs_from_the_common_dir() {
        let fx = Remote::new("upstream-drift-worktree");
        fx.peer_pushes_a_and_work_fetches();
        let linked = fx.root.join("linked");
        fixture_git(
            &fx.work(),
            &[
                "worktree",
                "add",
                "-q",
                "--track",
                "-b",
                "feat",
                linked.to_str().unwrap(),
                "main",
            ],
        );
        // `feat` tracks local `main` (remote "."), which is level with feat.
        assert_eq!(behind_upstream("a.txt", probe(&linked)), None);
        fixture_git(
            &linked,
            &["branch", "-q", "--set-upstream-to", "origin/main"],
        );
        let drift = behind_upstream("a.txt", probe(&linked)).expect("feat lacks origin/main");
        assert_eq!(drift.commits, 2);
    }

    #[test]
    fn packed_refs_resolve_and_a_hostile_upstream_name_is_not_printed() {
        let fx = Remote::new("upstream-drift-packed");
        fx.peer_pushes_a_and_work_fetches();
        let work = fx.work();
        fixture_git(&work, &["pack-refs", "--all"]);
        assert!(!work.join(".git/refs/remotes/origin/main").exists());
        assert_eq!(
            behind_upstream("a.txt", probe(&work)).map(|d| d.commits),
            Some(2)
        );
        assert!(command_safe("origin/main"));
        assert!(!command_safe("origin/`rm -rf ~`"));
        assert!(!command_safe("-x"));
    }

    #[test]
    fn a_remembered_unknown_expires_after_the_retry_window() {
        let root = TempRoot::new("upstream-drift-unknown");
        let (head, up) = ("a".repeat(40), "b".repeat(40));
        write_cache(&root, &head, &up, &Changes::Unknown);
        assert_eq!(read_cache(&root, &head, &up), Some(Changes::Unknown));
        let stale = format!(
            "{CACHE_MAGIC} {head} {up} unknown@{}\n",
            unix_now() - UNKNOWN_RETRY_SECS - 1
        );
        std::fs::write(root.join(CACHE_FILE), stale).unwrap();
        assert_eq!(
            read_cache(&root, &head, &up),
            None,
            "an old unknown is retried"
        );
        assert_eq!(
            read_cache(&root, &head, &"c".repeat(40)),
            None,
            "keyed by both refs"
        );
    }

    #[test]
    fn config_parser_reads_quoted_sections_and_ignores_comments() {
        let config = "[core]\n\tbare = false\n[branch \"main\"]\n\tremote = origin ; c\n\tmerge = \"refs/heads/main\"\n[branch \"other\"]\n\tremote = up\n";
        assert_eq!(
            branch_upstream(config, "main"),
            Some(("origin".into(), "refs/heads/main".into()))
        );
        assert_eq!(branch_upstream(config, "other"), None);
        assert_eq!(
            branch_upstream("[branch \"x\"]\nremote=..\nmerge=refs/heads/x", "x"),
            None
        );
    }
}
