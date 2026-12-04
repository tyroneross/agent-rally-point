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
//! 1. HEAD, the branch's upstream (from `.git/config`, mapped through the
//!    remote's fetch refspecs), and both commit ids are read straight from the
//!    git directory: loose ref files, then `packed-refs`. When HEAD and upstream
//!    name the same commit, the answer is "not behind" with no subprocess. That
//!    is the usual state.
//! 2. When they differ, the set of paths changed by `HEAD..upstream` is read from
//!    a cache file in the checkout's git directory, keyed by both commit ids.
//! 3. Only on a cache miss does one bounded `git log` run, and its result is
//!    cached under the same key, so the next edit pays nothing until a commit or
//!    fetch moves either ref.
//!
//! One [`Prober`] serves one edit: every path in a multi-file edit shares the
//! per-checkout answer in memory, so an edit pays at most one `git log` per
//! checkout, and every miss is charged against the edit's remaining allowance.
//!
//! Local refs only: nothing here fetches. Stale remote-tracking refs make silence
//! meaningless, so the age of the last fetch (`FETCH_HEAD` mtime) travels with a
//! positive answer.
//!
//! Every unsupported shape (detached HEAD, no upstream, no fetch refspec mapping
//! the upstream, reftable storage, a symlinked or unreadable git directory, a
//! git that fails) answers "nothing to say", never an error: this is an advisory
//! on a path that must not fail.

use std::cell::{Cell, RefCell};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Cap on commits walked. A checkout this far behind will be told "at least".
const MAX_COMMITS: usize = 2_000;
/// Cap on `git log` output; past this the result is treated as unknown.
const MAX_OUTPUT_BYTES: u64 = 8 << 20;
/// Cache file name inside the checkout's own git directory (per worktree).
const CACHE_FILE: &str = "rally-upstream-changes";
/// v2: records are `<count>\t<path>\0`, so any path git can hold round-trips.
const CACHE_MAGIC: &str = "rally-upstream-changes/v2";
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

/// One edit's view of upstream drift. Create one per before-write transaction
/// and ask it about every path the edit touches.
pub(crate) struct Prober<'a> {
    /// Directory a relative path is resolved against.
    base: &'a Path,
    /// Longest any single `git log` may run.
    cap: Duration,
    /// Nothing is spent past this instant, however many checkouts the edit
    /// spans. A miss gets `min(cap, until - now)`.
    until: Instant,
    /// Per git directory: the answer already computed for this edit (`None`
    /// = nothing to say for any path in that checkout).
    views: RefCell<Vec<(PathBuf, Option<Rc<View>>)>>,
    git_runs: Cell<usize>,
    /// Shared with whoever must be able to stop the lookup from outside: a
    /// `git log` child registered here is killed by [`LookupCancel::cancel`].
    cancel: Arc<LookupCancel>,
}

/// Lets the thread that owns the hook kill a lookup's `git log` child from
/// any exit path, so the child never outlives the process that started it.
#[derive(Debug, Default)]
pub(crate) struct LookupCancel {
    cancelled: AtomicBool,
    child: Mutex<Option<Child>>,
}

impl LookupCancel {
    /// Stop the lookup: no child starts after this, and a running one is
    /// killed and reaped before this returns. A cancelled lookup caches
    /// nothing, so the next edit asks again.
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(mut child) = self.slot().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<Child>> {
        self.child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct View {
    top: PathBuf,
    display: Option<String>,
    fetch_age_secs: Option<i64>,
    truncated: bool,
    counts: Vec<(String, usize)>,
}

struct Checkout {
    top: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
}

impl<'a> Prober<'a> {
    /// `cap` bounds one `git log`; `until` is the instant after which nothing
    /// more is spent, however many checkouts the edit spans. Callers compute
    /// `until` before handing the prober to another thread, so it can never
    /// end later than they planned to wait.
    pub(crate) fn new(base: &'a Path, cap: Duration, until: Instant) -> Self {
        Self {
            base,
            cap,
            until,
            views: RefCell::new(Vec::new()),
            git_runs: Cell::new(0),
            cancel: Arc::default(),
        }
    }

    /// Use `cancel` to stop this prober's `git log` from another thread.
    pub(crate) fn with_cancel(mut self, cancel: Arc<LookupCancel>) -> Self {
        self.cancel = cancel;
        self
    }

    /// How many `git log` processes this prober started.
    #[cfg(test)]
    pub(crate) fn git_runs(&self) -> usize {
        self.git_runs.get()
    }

    /// The upstream commits this checkout lacks that change `path`, or `None`
    /// when there are none or the question cannot be answered in budget.
    pub(crate) fn behind(&self, path: &str) -> Option<Drift> {
        let rel = path.strip_prefix("file:").unwrap_or(path);
        if rel.is_empty() {
            return None;
        }
        let file = if Path::new(rel).is_absolute() {
            PathBuf::from(rel)
        } else {
            self.base.join(rel)
        };
        let file = existing_prefix_canonical(&file)?;
        let checkout = find_checkout(&file)?;
        let view = self.view_for(&checkout)?;
        let repo_rel = relative_slash(&view.top, &file)?;
        let commits = view
            .counts
            .iter()
            .find(|(changed, _)| changed == &repo_rel)
            .map(|(_, count)| *count)
            .filter(|count| *count > 0)?;
        Some(Drift {
            commits,
            at_least: view.truncated,
            upstream: view.display.clone(),
            repo_rel,
            fetch_age_secs: view.fetch_age_secs,
        })
    }

    fn view_for(&self, checkout: &Checkout) -> Option<Rc<View>> {
        let key = checkout
            .git_dir
            .canonicalize()
            .unwrap_or_else(|_| checkout.git_dir.clone());
        if let Some((_, cached)) = self.views.borrow().iter().find(|(k, _)| *k == key) {
            return cached.clone();
        }
        let view = self.compute(checkout).map(Rc::new);
        self.views.borrow_mut().push((key, view.clone()));
        view
    }

    fn compute(&self, checkout: &Checkout) -> Option<View> {
        let head = std::fs::read_to_string(checkout.git_dir.join("HEAD")).ok()?;
        let branch_ref = head.trim().strip_prefix("ref: ")?.trim();
        let branch = branch_ref.strip_prefix("refs/heads/")?;
        let config = std::fs::read_to_string(checkout.common_dir.join("config")).ok()?;
        let (remote, merge) = branch_upstream(&config, branch)?;
        let upstream_ref = if remote == "." {
            merge.clone()
        } else {
            map_through_refspecs(&remote_fetch_refspecs(&config, &remote), &merge)?
        };
        let head_oid = resolve_ref(checkout, branch_ref)?;
        let upstream_oid = resolve_ref(checkout, &upstream_ref)?;
        if head_oid == upstream_oid {
            return None;
        }
        let budget = self
            .cap
            .min(self.until.saturating_duration_since(Instant::now()));
        let changes = match read_cache(&checkout.git_dir, &head_oid, &upstream_oid, budget) {
            Some(cached) => cached,
            None => {
                self.git_runs.set(self.git_runs.get() + 1);
                let computed = changed_paths(
                    &checkout.top,
                    &head_oid,
                    &upstream_oid,
                    budget,
                    &self.cancel,
                )?;
                write_cache(&checkout.git_dir, &head_oid, &upstream_oid, &computed);
                computed
            }
        };
        let Changes::Known { truncated, counts } = changes else {
            return None;
        };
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
        Some(View {
            top: checkout.top.clone(),
            display: command_safe(&display).then_some(display),
            fetch_age_secs: fetch_age_secs(&checkout.common_dir),
            truncated,
            counts,
        })
    }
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
    let values = section_values(config, "branch", branch);
    let remote = last_value(&values, "remote").filter(|value| remote_name_safe(value))?;
    let merge = last_value(&values, "merge")
        .filter(|value| value.starts_with("refs/") && ref_path_safe(value))?;
    Some((remote, merge))
}

/// Every `fetch` refspec of `[remote "<name>"]`, in file order.
fn remote_fetch_refspecs(config: &str, remote: &str) -> Vec<String> {
    section_values(config, "remote", remote)
        .into_iter()
        .filter(|(key, _)| key == "fetch")
        .map(|(_, value)| value)
        .collect()
}

/// The remote-tracking ref `merge` (a ref on the remote) lands in, per the
/// remote's fetch refspecs, as git's own upstream lookup does. Negative
/// refspecs (`^…`) are skipped rather than evaluated; a merge ref no refspec
/// maps gets `None` (silence).
fn map_through_refspecs(refspecs: &[String], merge: &str) -> Option<String> {
    for spec in refspecs {
        let spec = spec.strip_prefix('+').unwrap_or(spec);
        if spec.starts_with('^') {
            continue;
        }
        let Some((src, dst)) = spec.split_once(':') else {
            continue;
        };
        let mapped = match (src.split_once('*'), dst.split_once('*')) {
            (Some((src_pre, src_suf)), Some((dst_pre, dst_suf))) => merge
                .strip_prefix(src_pre)
                .and_then(|rest| rest.strip_suffix(src_suf))
                .map(|matched| format!("{dst_pre}{matched}{dst_suf}")),
            (None, None) if src == merge => Some(dst.to_string()),
            _ => None,
        };
        if let Some(mapped) = mapped {
            return (mapped.starts_with("refs/") && ref_path_safe(&mapped)).then_some(mapped);
        }
    }
    None
}

/// (lower-cased key, value) pairs of `[<section> "<sub>"]`, in file order.
fn section_values(config: &str, section: &str, sub: &str) -> Vec<(String, String)> {
    let mut inside = false;
    let mut out = Vec::new();
    for raw in config.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            inside = section_matches(line, section, sub);
            continue;
        }
        if !inside || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            out.push((key.trim().to_ascii_lowercase(), config_value(value)));
        }
    }
    out
}

fn last_value(values: &[(String, String)], key: &str) -> Option<String> {
    values
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
}

fn section_matches(header: &str, section: &str, sub: &str) -> bool {
    let Some(inner) = header
        .strip_prefix('[')
        .and_then(|s| s.rsplit_once(']'))
        .map(|(inner, _)| inner)
    else {
        return false;
    };
    let Some((name, quoted)) = inner.split_once(char::is_whitespace) else {
        return false;
    };
    name.eq_ignore_ascii_case(section)
        && quoted
            .trim()
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            == Some(sub)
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

/// A remote name is only ever used to find its own config section, so `/` is
/// fine (git allows `team/origin`). The value it maps to is checked separately.
fn remote_name_safe(value: &str) -> bool {
    !value.is_empty()
        && !value
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | '"' | ']'))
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
    /// `git log` could not finish in `budget`, or failed; stay silent for this
    /// ref pair for `UNKNOWN_RETRY_SECS`, unless a caller with a larger budget
    /// asks.
    Unknown { budget_ms: u64 },
    Known {
        truncated: bool,
        /// (path relative to top, upstream commits changing it).
        counts: Vec<(String, usize)>,
    },
}

/// `None` means "no answer and nothing worth remembering" (budget too small to
/// say anything about git's speed, or git could not start).
fn changed_paths(
    top: &Path,
    head: &str,
    upstream: &str,
    budget: Duration,
    cancel: &LookupCancel,
) -> Option<Changes> {
    #[cfg(debug_assertions)]
    let budget = {
        // Test seams, compiled out of release builds. `..._GIT_LOG` appends one
        // line per lookup so a test can count them without timing anything;
        // `..._GIT_DELAY_MS` simulates a slow `git log` by sleeping before it
        // starts.
        if let Ok(log) = std::env::var("RALLY_TEST_UPSTREAM_GIT_LOG") {
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
            {
                let _ = writeln!(file, "git log {head}..{upstream}");
            }
        }
        // The delay deliberately ignores the budget: it stands for a git that
        // does not return when asked, so only the caller's own bounds (the
        // collection cutoff, the cancel guard, process exit) can end the wait.
        let delay = std::env::var("RALLY_TEST_UPSTREAM_GIT_DELAY_MS")
            .ok()
            .and_then(|ms| ms.trim().parse::<u64>().ok())
            .map(Duration::from_millis)
            .unwrap_or_default();
        std::thread::sleep(delay);
        if delay >= budget {
            return timed_out(budget);
        }
        budget - delay
    };
    if budget.is_zero() {
        return None;
    }
    let program = "git";
    // Test seam, compiled out of release builds: run a stand-in for git so a
    // test can observe the child process the lookup starts.
    #[cfg(debug_assertions)]
    let program =
        std::env::var("RALLY_TEST_UPSTREAM_GIT_BIN").unwrap_or_else(|_| program.to_string());
    let mut command = Command::new(program);
    command
        .arg("-C")
        .arg(top)
        .args([
            "--no-optional-locks",
            "-c",
            "diff.relative=false",
            "log",
            "-z",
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
    let stdout = {
        // Spawn under the slot lock so a concurrent `cancel` either sees the
        // child (and kills it) or has already stopped any spawn.
        let mut slot = cancel.slot();
        if cancel.cancelled.load(Ordering::SeqCst) {
            return None;
        }
        let mut child = command.spawn().ok()?;
        let stdout = child.stdout.take();
        *slot = Some(child);
        stdout?
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let result = stdout.take(MAX_OUTPUT_BYTES + 1).read_to_end(&mut buf);
        let _ = tx.send(result.map(|_| buf));
    });
    let received = rx.recv_timeout(budget);
    // An empty slot means `cancel` already killed and reaped the child: the
    // answer is not trustworthy and nothing is cached.
    let mut child = cancel.slot().take()?;
    let output = match received {
        Ok(Ok(buf)) => buf,
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            return timed_out(budget);
        }
    };
    let status = child.wait().ok()?;
    if !status.success() || output.len() as u64 > MAX_OUTPUT_BYTES {
        return Some(Changes::Unknown {
            budget_ms: budget.as_millis() as u64,
        });
    }
    Some(parse_log(&output))
}

fn timed_out(budget: Duration) -> Option<Changes> {
    (budget >= MIN_BUDGET_TO_REMEMBER_TIMEOUT).then_some(Changes::Unknown {
        budget_ms: budget.as_millis() as u64,
    })
}

/// `git log -z --format=%x01 --name-only` writes, per commit, `\x01\0` then
/// `\n` followed by each changed path terminated by `\0`. Paths are raw bytes,
/// never C-quoted, so names with quotes, backslashes or tabs round-trip.
fn parse_log(raw: &[u8]) -> Changes {
    let mut commits = 0usize;
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    let mut after_marker = false;
    for token in raw.split(|byte| *byte == 0) {
        if token == b"\x01" {
            commits += 1;
            after_marker = true;
            continue;
        }
        let token = if after_marker {
            token.strip_prefix(b"\n").unwrap_or(token)
        } else {
            token
        };
        after_marker = false;
        if token.is_empty() {
            continue;
        }
        if let Ok(path) = std::str::from_utf8(token) {
            *counts.entry(path.to_string()).or_default() += 1;
        }
    }
    Changes::Known {
        truncated: commits >= MAX_COMMITS,
        counts: counts.into_iter().collect(),
    }
}

/// `budget` is what the caller could spend on a miss now. A remembered
/// "unknown" holds only for callers that could not have done better: one with
/// a larger budget than the attempt that timed out retries.
fn read_cache(git_dir: &Path, head: &str, upstream: &str, budget: Duration) -> Option<Changes> {
    let bytes = std::fs::read(git_dir.join(CACHE_FILE)).ok()?;
    let newline = bytes.iter().position(|byte| *byte == b'\n')?;
    let header = std::str::from_utf8(&bytes[..newline]).ok()?;
    let fields: Vec<&str> = header.split(' ').collect();
    let [magic, cached_head, cached_up, state] = fields.as_slice() else {
        return None;
    };
    if *magic != CACHE_MAGIC || *cached_head != head || *cached_up != upstream {
        return None;
    }
    let truncated = match *state {
        "complete" => false,
        "truncated" => true,
        other => {
            let (since, budget_ms) = other.strip_prefix("unknown@")?.split_once('@')?;
            let since: u64 = since.parse().ok()?;
            let budget_ms: u64 = budget_ms.parse().ok()?;
            let now = unix_now();
            // A timestamp from the future (clock moved, hand-edited file) is
            // not evidence of a recent attempt.
            let fresh = since <= now && now - since < UNKNOWN_RETRY_SECS;
            let no_better = budget.as_millis() as u64 <= budget_ms;
            return (fresh && no_better).then_some(Changes::Unknown { budget_ms });
        }
    };
    let counts = bytes[newline + 1..]
        .split(|byte| *byte == 0)
        .filter_map(|record| std::str::from_utf8(record).ok())
        .filter_map(|record| record.split_once('\t'))
        .filter_map(|(count, path)| Some((path.to_string(), count.parse().ok()?)))
        .collect();
    Some(Changes::Known { truncated, counts })
}

/// Best effort: a read-only git directory (some sandboxes) just means each edit
/// on a diverged checkout pays one bounded miss.
fn write_cache(git_dir: &Path, head: &str, upstream: &str, changes: &Changes) {
    let state = match changes {
        Changes::Unknown { budget_ms } => format!("unknown@{}@{budget_ms}", unix_now()),
        Changes::Known {
            truncated: false, ..
        } => "complete".to_string(),
        Changes::Known {
            truncated: true, ..
        } => "truncated".to_string(),
    };
    let mut body = format!("{CACHE_MAGIC} {head} {upstream} {state}\n").into_bytes();
    if let Changes::Known { counts, .. } = changes {
        for (path, count) in counts {
            body.extend_from_slice(format!("{count}\t{path}").as_bytes());
            body.push(0);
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
            fixture_git(&root, &["clone", "-q", remote.to_str().unwrap(), "peer"]);
            Self { root }
        }

        /// The peer changes `a.txt` twice and pushes; `work` fetches.
        pub(crate) fn peer_pushes_a_and_work_fetches(&self) {
            self.peer_commits(&[("a.txt", "a2\n"), ("a.txt", "a3\n")]);
        }

        /// One peer commit per (file, content), then push; `work` fetches.
        pub(crate) fn peer_commits(&self, edits: &[(&str, &str)]) {
            let peer = self.peer();
            for (file, content) in edits {
                std::fs::write(peer.join(file), content).unwrap();
                fixture_git(&peer, &["add", "--", file]);
                fixture_git(&peer, &["commit", "-q", "-m", "peer edit"]);
            }
            fixture_git(&peer, &["push", "-q", "origin", "main"]);
            fixture_git(&self.work(), &["fetch", "-q", "origin"]);
        }
    }

    fn prober(base: &Path) -> Prober<'_> {
        Prober::new(
            base,
            Duration::from_secs(5),
            Instant::now() + Duration::from_secs(5),
        )
    }

    fn behind(path: &str, base: &Path) -> Option<Drift> {
        prober(base).behind(path)
    }

    #[test]
    fn a_path_changed_upstream_and_missing_from_head_is_reported() {
        let fx = Remote::new("upstream-drift-behind");
        fx.peer_pushes_a_and_work_fetches();
        let work = fx.work();
        let drift = behind("a.txt", &work).expect("a.txt is behind");
        assert_eq!(drift.commits, 2);
        assert!(!drift.at_least);
        assert_eq!(drift.upstream.as_deref(), Some("origin/main"));
        assert_eq!(drift.repo_rel, "a.txt");
        assert!(
            drift.fetch_age_secs.is_some(),
            "a fetch ran, so FETCH_HEAD exists"
        );
        // The `file:` scope form and an absolute path resolve the same file.
        assert_eq!(behind("file:a.txt", &work), Some(drift.clone()));
        let absolute = work.join("a.txt");
        assert_eq!(
            behind(absolute.to_str().unwrap(), Path::new("/")),
            Some(drift)
        );
        // A later edit is answered from the cache, without git.
        let cache = std::fs::read(work.join(".git").join(CACHE_FILE)).unwrap();
        assert!(cache.starts_with(CACHE_MAGIC.as_bytes()));
        let cached_only = Prober::new(&work, Duration::ZERO, Instant::now());
        assert_eq!(cached_only.behind("a.txt").map(|d| d.commits), Some(2));
        assert_eq!(cached_only.git_runs(), 0);
    }

    #[test]
    fn a_path_unchanged_upstream_is_silent() {
        let fx = Remote::new("upstream-drift-unchanged");
        fx.peer_pushes_a_and_work_fetches();
        assert_eq!(behind("b.txt", &fx.work()), None);
        assert_eq!(behind("new/file.txt", &fx.work()), None);
    }

    #[test]
    fn a_branch_without_upstream_is_silent() {
        let fx = Remote::new("upstream-drift-no-upstream");
        fx.peer_pushes_a_and_work_fetches();
        fixture_git(&fx.work(), &["switch", "-q", "-c", "local-only"]);
        assert_eq!(behind("a.txt", &fx.work()), None);
    }

    #[test]
    fn a_path_outside_any_git_repo_is_silent() {
        let root = TempRoot::new("upstream-drift-no-git");
        std::fs::write(root.join("a.txt"), "x").unwrap();
        assert_eq!(behind("a.txt", &root), None);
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
        assert_eq!(behind("a.txt", &linked), None);
        fixture_git(
            &linked,
            &["branch", "-q", "--set-upstream-to", "origin/main"],
        );
        let drift = behind("a.txt", &linked).expect("feat lacks origin/main");
        assert_eq!(drift.commits, 2);
    }

    #[test]
    fn packed_refs_resolve_and_a_hostile_upstream_name_is_not_printed() {
        let fx = Remote::new("upstream-drift-packed");
        fx.peer_pushes_a_and_work_fetches();
        let work = fx.work();
        fixture_git(&work, &["pack-refs", "--all"]);
        assert!(!work.join(".git/refs/remotes/origin/main").exists());
        assert_eq!(behind("a.txt", &work).map(|d| d.commits), Some(2));
        assert!(command_safe("origin/main"));
        assert!(!command_safe("origin/`rm -rf ~`"));
        assert!(!command_safe("-x"));
    }

    /// Item: one probe per edit. Every path of an edit shares one `git log`,
    /// even when the cache cannot be written.
    #[test]
    fn one_edit_runs_git_once_for_many_paths_even_without_a_cache() {
        let fx = Remote::new("upstream-drift-one-probe");
        fx.peer_pushes_a_and_work_fetches();
        let work = fx.work();
        let git_dir = work.join(".git");
        set_readonly(&git_dir, true);
        let edit = prober(&work);
        assert!(edit.behind("a.txt").is_some());
        for i in 0..7 {
            assert_eq!(edit.behind(&format!("f{i}.txt")), None);
        }
        assert!(edit.behind("a.txt").is_some());
        assert_eq!(edit.git_runs(), 1, "eight paths, one git log");
        assert!(
            !git_dir.join(CACHE_FILE).exists(),
            "cache really unwritable"
        );
        set_readonly(&git_dir, false);
    }

    pub(crate) fn set_readonly(dir: &Path, readonly: bool) {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if readonly { 0o555 } else { 0o755 };
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn a_path_git_would_quote_still_matches() {
        let fx = Remote::new("upstream-drift-quoted-name");
        let odd = "we\"ird\\name\twith tab.txt";
        std::fs::write(fx.work().join(odd), "1").unwrap();
        fixture_git(&fx.work(), &["add", "--", odd]);
        fixture_git(&fx.work(), &["commit", "-q", "-m", "odd"]);
        fixture_git(&fx.work(), &["push", "-q", "origin", "main"]);
        fixture_git(&fx.root.join("peer"), &["pull", "-q", "origin", "main"]);
        fx.peer_commits(&[(odd, "2")]);
        let drift = behind(odd, &fx.work()).expect("odd name is behind");
        assert_eq!(drift.commits, 1);
        assert_eq!(drift.repo_rel, odd);
        // And it survives the cache round trip.
        let work = fx.work();
        let cached_only = Prober::new(&work, Duration::ZERO, Instant::now());
        assert_eq!(cached_only.behind(odd).map(|d| d.commits), Some(1));
    }

    #[test]
    fn a_remembered_unknown_expires_and_never_binds_a_larger_budget() {
        let root = TempRoot::new("upstream-drift-unknown");
        let (head, up) = ("a".repeat(40), "b".repeat(40));
        let ms = Duration::from_millis;
        write_cache(&root, &head, &up, &Changes::Unknown { budget_ms: 250 });
        assert_eq!(
            read_cache(&root, &head, &up, ms(250)),
            Some(Changes::Unknown { budget_ms: 250 })
        );
        assert_eq!(
            read_cache(&root, &head, &up, ms(1_000)),
            None,
            "a caller with more time retries past a cached timeout"
        );
        let write_state = |state: String| {
            std::fs::write(
                root.join(CACHE_FILE),
                format!("{CACHE_MAGIC} {head} {up} {state}\n"),
            )
            .unwrap();
        };
        write_state(format!(
            "unknown@{}@250",
            unix_now() - UNKNOWN_RETRY_SECS - 1
        ));
        assert_eq!(read_cache(&root, &head, &up, ms(100)), None, "old unknown");
        write_state(format!("unknown@{}@250", unix_now() + 3_600));
        assert_eq!(
            read_cache(&root, &head, &up, ms(100)),
            None,
            "a future timestamp is stale, not fresh"
        );
        assert_eq!(
            read_cache(&root, &head, &"c".repeat(40), ms(100)),
            None,
            "keyed by both refs"
        );
    }

    #[test]
    fn a_squeezed_timeout_is_not_remembered() {
        assert_eq!(timed_out(Duration::from_millis(50)), None);
        assert_eq!(
            timed_out(Duration::from_millis(300)),
            Some(Changes::Unknown { budget_ms: 300 })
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
            branch_upstream("[branch \"x\"]\nremote=\nmerge=refs/heads/x", "x"),
            None,
            "an empty remote is no upstream"
        );
        assert_eq!(
            branch_upstream("[branch \"x\"]\nremote=o\nmerge=refs/heads/../x", "x"),
            None,
            "a merge ref with `..` is refused"
        );
    }

    #[test]
    fn upstream_maps_through_the_remote_fetch_refspec() {
        let specs = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            map_through_refspecs(
                &specs(&["+refs/heads/*:refs/remotes/origin/*"]),
                "refs/heads/main"
            ),
            Some("refs/remotes/origin/main".into())
        );
        assert_eq!(
            map_through_refspecs(
                &specs(&["^refs/heads/main", "+refs/heads/*:refs/remotes/team/up/*"]),
                "refs/heads/main"
            ),
            Some("refs/remotes/team/up/main".into())
        );
        assert_eq!(
            map_through_refspecs(
                &specs(&["refs/heads/main:refs/mirror/main"]),
                "refs/heads/main"
            ),
            Some("refs/mirror/main".into())
        );
        assert_eq!(
            map_through_refspecs(
                &specs(&["+refs/heads/dev:refs/remotes/o/dev"]),
                "refs/heads/main"
            ),
            None,
            "no refspec maps the branch: silence"
        );
        assert_eq!(map_through_refspecs(&[], "refs/heads/main"), None);
    }

    #[test]
    fn a_remote_with_a_slash_and_a_custom_refspec_is_followed() {
        let fx = Remote::new("upstream-drift-refspec");
        let work = fx.work();
        let remote = fx.root.join("remote.git");
        fixture_git(
            &work,
            &["remote", "add", "team/up", remote.to_str().unwrap()],
        );
        let set = |key: &str, value: &str| {
            crate::test_git_fixture::fixture_git_command(&work)
                .args(["config", key, value])
                .output()
                .unwrap();
        };
        set(
            "remote.team/up.fetch",
            "+refs/heads/*:refs/remotes/mirror/*",
        );
        set("branch.main.remote", "team/up");
        set("branch.main.merge", "refs/heads/main");
        fx.peer_pushes_a_and_work_fetches();
        fixture_git(&work, &["fetch", "-q", "team/up"]);
        let drift = behind("a.txt", &work).expect("followed the refspec");
        assert_eq!(drift.commits, 2);
        assert_eq!(drift.upstream.as_deref(), Some("mirror/main"));
    }
}
