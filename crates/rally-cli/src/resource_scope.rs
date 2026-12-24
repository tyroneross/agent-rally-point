use serde::{Deserialize, Serialize};
use std::path::{Component, Path};

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ResourceType {
    Workspace,
    Repo,
    File,
    Dir,
    Branch,
    Commit,
    Port,
    Process,
    Service,
    Task,
    CrossRepo,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AccessMode {
    Exclusive,
    SharedRead,
    Advisory,
    Namespace,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(crate) struct ResourceScope {
    pub(crate) resource_type: ResourceType,
    pub(crate) identifier: String,
    pub(crate) access: AccessMode,
}

impl ResourceScope {
    pub(crate) fn parse_claim_scope(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if raw.is_empty() || is_lineage_or_marker_scope(raw) {
            return None;
        }

        let (access, rest) = parse_access_prefix(raw);
        let (kind, identifier) = rest.split_once(':')?;
        let resource_type = parse_resource_type(kind)?;
        let identifier = canonical_identifier(resource_type.clone(), identifier);
        if identifier.is_empty() {
            return None;
        }
        let access = access.unwrap_or_else(|| default_access(&resource_type));
        Some(Self {
            resource_type,
            identifier,
            access,
        })
    }

    pub(crate) fn canonical_key(&self) -> String {
        format!(
            "{}:{}",
            self.resource_type.as_str(),
            self.identifier.as_str()
        )
    }

    pub(crate) fn conflicts_with(&self, other: &Self) -> bool {
        if !access_modes_conflict(self.access, other.access) {
            return false;
        }
        resources_overlap(self, other)
    }
}

impl ResourceType {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Repo => "repo",
            Self::File => "file",
            Self::Dir => "dir",
            Self::Branch => "branch",
            Self::Commit => "commit",
            Self::Port => "port",
            Self::Process => "process",
            Self::Service => "service",
            Self::Task => "task",
            Self::CrossRepo => "cross-repo",
        }
    }
}

fn parse_access_prefix(raw: &str) -> (Option<AccessMode>, &str) {
    let Some((prefix, rest)) = raw.split_once(':') else {
        return (None, raw);
    };
    let access = match prefix {
        "exclusive" => Some(AccessMode::Exclusive),
        "shared_read" | "shared-read" => Some(AccessMode::SharedRead),
        "advisory" => Some(AccessMode::Advisory),
        "namespace" => Some(AccessMode::Namespace),
        _ => None,
    };
    match access {
        Some(mode) => (Some(mode), rest),
        None => (None, raw),
    }
}

fn parse_resource_type(kind: &str) -> Option<ResourceType> {
    match kind {
        "workspace" => Some(ResourceType::Workspace),
        "repo" => Some(ResourceType::Repo),
        "file" => Some(ResourceType::File),
        "dir" => Some(ResourceType::Dir),
        "branch" => Some(ResourceType::Branch),
        "commit" => Some(ResourceType::Commit),
        "port" => Some(ResourceType::Port),
        "process" => Some(ResourceType::Process),
        "service" => Some(ResourceType::Service),
        "task" => Some(ResourceType::Task),
        "cross-repo" | "cross_repo" => Some(ResourceType::CrossRepo),
        _ => None,
    }
}

fn default_access(resource_type: &ResourceType) -> AccessMode {
    match resource_type {
        ResourceType::Dir | ResourceType::Repo | ResourceType::Workspace => AccessMode::Namespace,
        _ => AccessMode::Exclusive,
    }
}

fn canonical_identifier(resource_type: ResourceType, raw: &str) -> String {
    let raw = raw.trim();
    match resource_type {
        ResourceType::File | ResourceType::Dir => canonical_path(raw),
        ResourceType::Port => raw
            .parse::<u16>()
            .map(|port| port.to_string())
            .unwrap_or_else(|_| raw.to_string()),
        ResourceType::Commit => raw.to_ascii_lowercase(),
        ResourceType::CrossRepo => {
            let mut parts = raw
                .split('+')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>();
            parts.sort();
            parts.dedup();
            parts.join("+")
        }
        _ => raw.to_string(),
    }
}

fn canonical_path(raw: &str) -> String {
    let raw = raw.strip_prefix("./").unwrap_or(raw);
    let path = Path::new(raw);
    let mut parts = Vec::<String>::new();
    let absolute = path.is_absolute();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !parts.is_empty() {
                    parts.pop();
                }
            }
            Component::Normal(part) => parts.push(part.to_string_lossy().to_string()),
            Component::RootDir | Component::Prefix(_) => {}
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else {
        joined
    }
}

pub(crate) fn is_lineage_or_marker_scope(raw: &str) -> bool {
    raw == "external-intake"
        || raw == "backlog-item"
        || raw.starts_with("run:")
        || raw.starts_with("step:")
        || raw.starts_with("parent-step:")
        || raw.starts_with("owns:")
        || raw.starts_with("produces:")
        || raw.starts_with("depends:")
}

/// Marks a release's evidence entry that names what it released, or where the
/// caller placed it in a run. The fact's own `scope` closes every claim that
/// shares an entry, so what must not close anything is recorded here.
pub(crate) const RELEASE_SCOPE_PREFIX: &str = "release_scope:";

/// Append `scope` to a release's evidence, as many entries as fit the bound.
/// Lineage goes first: `rally dag` reads it.
pub(crate) fn record_release_scope(evidence: &mut Vec<String>, mut scope: Vec<String>) {
    scope.sort_by_key(|entry| !is_lineage_or_marker_scope(entry));
    let free = rally_protocol::ledger::MAX_EVIDENCE_ITEMS.saturating_sub(evidence.len());
    evidence.extend(
        scope
            .into_iter()
            .take(free)
            .map(|entry| format!("{RELEASE_SCOPE_PREFIX}{entry}")),
    );
}

/// `scope` without lineage markers, for a release that Rally writes itself: the
/// caller did not place it in a run.
pub(crate) fn without_lineage(scope: &[String]) -> Vec<String> {
    scope
        .iter()
        .filter(|entry| !is_lineage_or_marker_scope(entry))
        .cloned()
        .collect()
}

/// Every resource type a claim scope may name, in the order the README lists
/// them. Rendered into the rejection message so a refused caller reads the
/// legal vocabulary instead of going to find the docs.
const KNOWN_RESOURCE_TYPES: &str =
    "workspace, repo, file, dir, branch, commit, port, process, service, task, cross-repo";

/// Why a `claim`'s scope list was refused before it reached the ledger.
///
/// A claim exists to reserve a resource. A claim whose scope names no parseable
/// resource reserves nothing: `parse_claim_scope` drops it, so `conflicts_with`
/// never fires for it and `check before-write` never sees it — yet it still
/// counts in `active_claims` and reads to every peer as coordination that is
/// not there. That ghost is worse than no claim at all, because a peer backs
/// off work nothing is actually protecting. Both shapes below produce it.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum ClaimScopeRejection {
    /// Nothing named a resource: no `--path`/`--resource`/`--scope` at all, or
    /// only lineage markers, which record provenance rather than ownership.
    NoResource,
    /// At least one entry carries no known `type:` prefix, so it parses to
    /// nothing. Kept distinct from `NoResource` because the operator's next
    /// move differs — fix the spelling, not add a scope.
    Unparseable(Vec<String>),
}

impl ClaimScopeRejection {
    /// The single human line printed on stderr (and carried in the `--json`
    /// error envelope). States what was refused, why it protects nothing, and
    /// the exact flag that fixes it.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NoResource => format!(
                "claim refused: no resource scope. A claim must name what it reserves — \
                 pass --path <file>, or --scope <type:identifier> with one of: {KNOWN_RESOURCE_TYPES}. \
                 Lineage markers (run:, step:, parent-step:, owns:, produces:, depends:) record \
                 provenance, not ownership, and reserve nothing. Nothing was written: a scope-less \
                 claim shows up in `rally room` as active coordination that protects no resource."
            ),
            Self::Unparseable(offenders) => {
                let listed = offenders
                    .iter()
                    .map(|scope| format!("'{scope}'"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "claim refused: scope {listed} has no known resource type. A claim scope is \
                     `type:identifier`, optionally prefixed with an access mode (exclusive:, \
                     shared_read:, advisory:, namespace:). Known types: {KNOWN_RESOURCE_TYPES}. \
                     For a file use --path <file>. Nothing was written: a scope that parses to \
                     nothing is invisible to conflict detection and to `check before-write`, so \
                     peers would read protection that is not there."
                )
            }
        }
    }
}

/// Gate a `claim`'s scope list at the argument boundary, before any durable
/// write. Applies to `claim` only — prose kinds (`fact`, `artifact`,
/// `decision`, `note`, …) keep free-form scopes per the charter, because they
/// describe rather than reserve.
///
/// Rejects on the first of two conditions, checked in this order:
///  1. any entry that is neither a parseable resource scope nor a lineage
///     marker — a typo like `files:x` alongside a good scope still hides a
///     resource the caller believed it had reserved;
///  2. zero parseable resource scopes across the whole list.
pub(crate) fn validate_claim_scopes(scopes: &[String]) -> Result<(), ClaimScopeRejection> {
    let mut offenders = Vec::new();
    let mut resources = 0usize;
    for raw in scopes {
        if ResourceScope::parse_claim_scope(raw).is_some() {
            resources += 1;
        } else if !is_lineage_or_marker_scope(raw.trim()) {
            offenders.push(raw.clone());
        }
    }
    if !offenders.is_empty() {
        return Err(ClaimScopeRejection::Unparseable(offenders));
    }
    if resources == 0 {
        return Err(ClaimScopeRejection::NoResource);
    }
    Ok(())
}

fn access_modes_conflict(a: AccessMode, b: AccessMode) -> bool {
    !matches!(
        (a, b),
        (AccessMode::Advisory, _)
            | (_, AccessMode::Advisory)
            | (AccessMode::SharedRead, AccessMode::SharedRead)
            | (AccessMode::SharedRead, AccessMode::Exclusive)
            | (AccessMode::Exclusive, AccessMode::SharedRead)
    )
}

/// The wildcard identifier that makes a namespace root deliberately room-wide.
/// Spelled explicitly (`workspace:*`, `repo:*`) so breadth is a stated intent
/// rather than a side effect of the type lattice. `claim_authority` gates who
/// may hold one.
pub(crate) const WILDCARD_IDENTIFIER: &str = "*";

impl ResourceType {
    /// A namespace ROOT — a type that can contain finer-grained resources.
    /// Roots are the only scopes whose overlap is decided by containment
    /// rather than by identity.
    pub(crate) fn is_namespace_root(&self) -> bool {
        matches!(self, Self::Workspace | Self::Repo)
    }
}

/// Does namespace root `root` contain `other`?
///
/// RC-037: this used to be answered by TYPE alone — `(Workspace, _) => true`
/// made a `workspace:` scope overlap every scope of every type regardless of
/// identifier, and `(Repo, File | Dir) => true` did the same one rung down.
/// A single `rally say claim --scope workspace:zzz` therefore conflicted with
/// every later claim in the room, and `store::append_fact` hard-errors on a
/// claim conflict, so the first writer locked every other agent out of
/// claiming anything, permanently, from any scope identifier at all.
///
/// Containment is now decided by IDENTIFIER, and only when the identifier
/// actually answers the question:
///   - `*` is the explicit room-wide wildcard and contains everything.
///   - a path-shaped root contains a path-shaped scope beneath it.
///   - an opaque identifier (`workspace:zzz`, `repo:some-name`) answers
///     nothing about whether `src/lib.rs` lives inside it, so it contains
///     NOTHING but itself.
///
/// The last case is the deliberate one. Rally is an advisory coordination
/// tool, and an unknowable containment relation must fail OPEN — reporting a
/// conflict it cannot substantiate is what produced the room-wide lockout.
/// An agent that genuinely means "I own everything here" says so with the
/// wildcard, which is authority-gated in `claim_authority::breadth_violation`.
fn root_contains(root: &ResourceScope, other: &ResourceScope) -> bool {
    if root.identifier == WILDCARD_IDENTIFIER {
        return true;
    }
    match other.resource_type {
        ResourceType::File | ResourceType::Dir | ResourceType::Repo | ResourceType::Workspace => {
            path_contains(&root.identifier, &other.identifier)
        }
        _ => false,
    }
}

fn resources_overlap(a: &ResourceScope, b: &ResourceScope) -> bool {
    if a.resource_type == b.resource_type && a.identifier == b.identifier {
        return true;
    }

    if a.resource_type.is_namespace_root() && root_contains(a, b) {
        return true;
    }
    if b.resource_type.is_namespace_root() && root_contains(b, a) {
        return true;
    }

    match (&a.resource_type, &b.resource_type) {
        (ResourceType::Dir, ResourceType::File) => path_contains(&a.identifier, &b.identifier),
        (ResourceType::File, ResourceType::Dir) => path_contains(&b.identifier, &a.identifier),
        (ResourceType::Dir, ResourceType::Dir) => {
            path_contains(&a.identifier, &b.identifier)
                || path_contains(&b.identifier, &a.identifier)
        }
        _ => false,
    }
}

fn path_contains(parent: &str, child: &str) -> bool {
    parent == child || child.starts_with(&format!("{parent}/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn claim_scope_validation_accepts_every_known_resource_type() {
        // The eleven types the README documents must each survive the gate on
        // their own, or the gate is narrower than the documented vocabulary.
        for scope in [
            "workspace:main",
            "repo:agent-rally-point",
            "file:src/lib.rs",
            "dir:crates",
            "branch:main",
            "commit:abc123",
            "port:8080",
            "process:1234",
            "service:postgres-dev",
            "task:t-1",
            "cross-repo:a+b",
        ] {
            assert_eq!(
                validate_claim_scopes(&scopes(&[scope])),
                Ok(()),
                "documented resource type must be claimable: {scope}"
            );
        }
    }

    #[test]
    fn claim_scope_validation_accepts_access_prefixed_scopes() {
        assert_eq!(
            validate_claim_scopes(&scopes(&["shared_read:file:src/lib.rs"])),
            Ok(())
        );
        assert_eq!(
            validate_claim_scopes(&scopes(&["advisory:service:postgres-dev"])),
            Ok(())
        );
    }

    #[test]
    fn claim_scope_validation_rejects_unknown_type_prefix() {
        // The reported defect: `garbage-scope` committed ok:true and reserved
        // nothing.
        assert_eq!(
            validate_claim_scopes(&scopes(&["garbage-scope"])),
            Err(ClaimScopeRejection::Unparseable(scopes(&["garbage-scope"])))
        );
        // A near-miss on a real type is the likelier field typo, and it must
        // fail the same way rather than pass as prose.
        assert_eq!(
            validate_claim_scopes(&scopes(&["files:src/lib.rs"])),
            Err(ClaimScopeRejection::Unparseable(scopes(&[
                "files:src/lib.rs"
            ])))
        );
    }

    #[test]
    fn claim_scope_validation_rejects_empty_scope_list() {
        assert_eq!(
            validate_claim_scopes(&[]),
            Err(ClaimScopeRejection::NoResource)
        );
    }

    #[test]
    fn claim_scope_validation_rejects_type_prefix_with_no_identifier() {
        // `file:` parses to an empty identifier, which reserves nothing.
        assert_eq!(
            validate_claim_scopes(&scopes(&["file:"])),
            Err(ClaimScopeRejection::Unparseable(scopes(&["file:"])))
        );
    }

    #[test]
    fn claim_scope_validation_rejects_lineage_markers_alone() {
        // Lineage records provenance, not ownership. A claim carrying only
        // run/step markers is the empty-scope defect wearing a prefix.
        assert_eq!(
            validate_claim_scopes(&scopes(&["run:r1", "step:s1"])),
            Err(ClaimScopeRejection::NoResource)
        );
    }

    #[test]
    fn claim_scope_validation_allows_lineage_markers_beside_a_real_resource() {
        // The normal workstream shape: a path-scoped claim stamped with the
        // run/step it belongs to.
        assert_eq!(
            validate_claim_scopes(&scopes(&["file:src/lib.rs", "run:r1", "step:s1"])),
            Ok(())
        );
        // The external-intake sentinel `say` appends is a marker too.
        assert_eq!(
            validate_claim_scopes(&scopes(&["file:/tmp/outside.rs", "external-intake"])),
            Ok(())
        );
    }

    #[test]
    fn claim_scope_validation_rejects_junk_mixed_with_a_valid_scope() {
        // A typo'd second scope must not ride in on a valid first one: the
        // caller believes both resources are reserved, and one is not.
        assert_eq!(
            validate_claim_scopes(&scopes(&["file:src/lib.rs", "garbage-scope"])),
            Err(ClaimScopeRejection::Unparseable(scopes(&["garbage-scope"])))
        );
    }

    #[test]
    fn claim_scope_rejection_messages_name_the_fix() {
        let unparseable = ClaimScopeRejection::Unparseable(scopes(&["garbage-scope"])).message();
        assert!(
            unparseable.contains("garbage-scope"),
            "message must quote the offending scope: {unparseable}"
        );
        assert!(
            unparseable.contains("cross-repo"),
            "message must list the legal types: {unparseable}"
        );
        let empty = ClaimScopeRejection::NoResource.message();
        assert!(
            empty.contains("--path"),
            "message must name the flag that fixes it: {empty}"
        );
    }

    #[test]
    fn resource_scope_canonicalizes_file_paths() {
        let scope = ResourceScope::parse_claim_scope("file:./src/../src/lib.rs").unwrap();
        assert_eq!(scope.resource_type, ResourceType::File);
        assert_eq!(scope.identifier, "src/lib.rs");
        assert_eq!(scope.access, AccessMode::Exclusive);
        assert_eq!(scope.canonical_key(), "file:src/lib.rs");
    }

    #[test]
    fn resource_scope_parses_access_prefixes() {
        let scope = ResourceScope::parse_claim_scope("shared_read:file:src/lib.rs").unwrap();
        assert_eq!(scope.access, AccessMode::SharedRead);
        assert_eq!(scope.canonical_key(), "file:src/lib.rs");

        let dir = ResourceScope::parse_claim_scope("dir:src").unwrap();
        assert_eq!(dir.access, AccessMode::Namespace);
    }

    #[test]
    fn resource_scope_ignores_lineage_markers() {
        assert!(ResourceScope::parse_claim_scope("run:abc").is_none());
        assert!(ResourceScope::parse_claim_scope("step:structured-scopes").is_none());
        assert!(ResourceScope::parse_claim_scope("external-intake").is_none());
    }

    #[test]
    fn resource_scope_conflicts_same_file_exclusive() {
        let a = ResourceScope::parse_claim_scope("file:src/lib.rs").unwrap();
        let b = ResourceScope::parse_claim_scope("file:./src/lib.rs").unwrap();
        assert!(a.conflicts_with(&b));
    }

    #[test]
    fn resource_scope_conflicts_parent_dir_and_child_file() {
        let dir = ResourceScope::parse_claim_scope("dir:src").unwrap();
        let file = ResourceScope::parse_claim_scope("file:src/lib.rs").unwrap();
        assert!(dir.conflicts_with(&file));
    }

    #[test]
    fn resource_scope_allows_shared_read_with_exclusive() {
        let reader = ResourceScope::parse_claim_scope("shared_read:file:src/lib.rs").unwrap();
        let writer = ResourceScope::parse_claim_scope("file:src/lib.rs").unwrap();
        assert!(!reader.conflicts_with(&writer));
    }

    /// RC-037 adversarial control. Revert `root_contains` to the old
    /// `(Workspace, _) => true` arm and this test fails: an opaque workspace
    /// identifier would once again conflict with an unrelated file path, which
    /// is what locked every agent out of claiming room-wide.
    #[test]
    fn resource_scope_opaque_workspace_does_not_swallow_every_scope() {
        let workspace = ResourceScope::parse_claim_scope("workspace:zzz").unwrap();
        for other in [
            "file:src/lib.rs",
            "dir:crates",
            "branch:main",
            "port:8080",
            "task:build",
            "repo:some-other-repo",
            "workspace:yyy",
        ] {
            let scope = ResourceScope::parse_claim_scope(other).unwrap();
            assert!(
                !workspace.conflicts_with(&scope),
                "workspace:zzz must not conflict with {other} — it says nothing about whether \
                 {other} lives inside it"
            );
            assert!(
                !scope.conflicts_with(&workspace),
                "conflict must stay symmetric for {other}"
            );
        }
    }

    /// Same control one rung down: an opaque `repo:` identifier must not
    /// conflict with every path in the room.
    #[test]
    fn resource_scope_opaque_repo_does_not_swallow_every_path() {
        let repo = ResourceScope::parse_claim_scope("repo:agent-rally-point").unwrap();
        let file = ResourceScope::parse_claim_scope("file:src/lib.rs").unwrap();
        let dir = ResourceScope::parse_claim_scope("dir:crates").unwrap();
        assert!(!repo.conflicts_with(&file));
        assert!(!repo.conflicts_with(&dir));
        assert!(!file.conflicts_with(&repo));
    }

    /// Breadth is still expressible — it just has to be SAID. The explicit
    /// wildcard keeps the old room-wide semantics for the agent that means it.
    #[test]
    fn resource_scope_wildcard_root_still_contains_everything() {
        let wildcard = ResourceScope::parse_claim_scope("workspace:*").unwrap();
        let file = ResourceScope::parse_claim_scope("file:src/lib.rs").unwrap();
        let port = ResourceScope::parse_claim_scope("port:8080").unwrap();
        assert!(wildcard.conflicts_with(&file));
        assert!(file.conflicts_with(&wildcard));
        assert!(wildcard.conflicts_with(&port));

        let repo_wildcard = ResourceScope::parse_claim_scope("repo:*").unwrap();
        assert!(repo_wildcard.conflicts_with(&file));
    }

    /// A path-shaped root still contains the paths beneath it — the useful
    /// half of containment survives, because the identifier answers the
    /// question.
    #[test]
    fn resource_scope_path_shaped_root_contains_paths_beneath_it() {
        let root = ResourceScope::parse_claim_scope("workspace:crates/rally-cli").unwrap();
        let inside = ResourceScope::parse_claim_scope("file:crates/rally-cli/src/lib.rs").unwrap();
        let outside = ResourceScope::parse_claim_scope("file:crates/rally-ui/src/main.rs").unwrap();
        assert!(root.conflicts_with(&inside));
        assert!(!root.conflicts_with(&outside));
    }

    #[test]
    fn resource_scope_allows_advisory_overlap() {
        let advisory = ResourceScope::parse_claim_scope("advisory:file:src/lib.rs").unwrap();
        let writer = ResourceScope::parse_claim_scope("file:src/lib.rs").unwrap();
        assert!(!advisory.conflicts_with(&writer));
    }
}
