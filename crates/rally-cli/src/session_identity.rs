// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Session identity registry — layered runtime identity distinct from tool id.
//!
//! ## Why
//! `tool_type` ("claude_code", "codex") cannot prove *which* terminal, pane,
//! process, or cloud worker acted. The protocol north star
//! ([`docs/PROTOCOL-NORTH-STAR.md`](../../../docs/PROTOCOL-NORTH-STAR.md))
//! requires layered identity so thousands of agents can be targeted and
//! verified:
//!
//! ```text
//! endpoint_id  — stable-ish addressable place (pane, tty, process, cloud job)
//! session_id   — a fresh live lease occupying an endpoint
//! ```
//!
//! When an endpoint restarts, is re-used, or changes actor, a **new
//! `session_id`** is issued while the **`endpoint_id` lineage is preserved**.
//! This is what answers "which Claude received it?": a Rally ACK from a specific
//! `from_session_id` is proof; transport to a pane is not.
//!
//! ## Charter alignment
//! This module is **pure derivation** — it reads no global state, writes no
//! ledger, spawns nothing. The only impurity is the thin
//! [`EndpointInputs::from_env`] boundary constructor, which reads env + process
//! metadata once at a call site; the derivation functions it feeds are pure and
//! unit-tested without env. Rally facilitates; the host executes.
//!
//! ## Compatibility
//! Older events carry only `tool`. [`ProtocolSessionIdentity::from_legacy_tool`]
//! synthesizes a stable identity for them so replay never breaks. The
//! synthesized endpoint/session ids are namespaced `legacy:` and report
//! [`ProtocolSessionIdentity::is_legacy`] so callers can distinguish a real
//! live lease from a back-filled one.
//!
//! ## Staged compatibility
//! Live lease creation is wired into the CLI. A few legacy comparison helpers
//! remain test-backed for replay compatibility and carry narrow dead-code
//! allowances until their remaining call sites migrate.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(crate) const SESSION_CLOSE_TOKEN_ENV: &str = "RALLY_SESSION_CLOSE_TOKEN";
pub(crate) const SESSION_CLOSE_TOKEN_HASH_PREFIX: &str = "protocol:session_close_token_sha256=";
pub(crate) const SESSION_CLOSE_TOKEN_REVEAL_PREFIX: &str = "protocol:session_close_token=";

pub(crate) fn session_close_token_hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

pub(crate) fn session_close_token_hash_marker(token: &str) -> String {
    format!(
        "{SESSION_CLOSE_TOKEN_HASH_PREFIX}{}",
        session_close_token_hash(token)
    )
}

/// Identity-string charset: lowercase alphanumerics plus the structural
/// separators this module emits (`:` segment, `#` lease, `.` `-` `_` literal).
/// Everything else collapses to `-` so ids stay log/filesystem/url safe.
fn sanitize_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        let keep = ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_');
        if keep {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            // Collapse runs of separators (incl. `:` `#` `/` whitespace) to one `-`.
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Raw runtime signals observed at a call site. Every field is optional: the
/// derivation picks the highest-fidelity signal present and records whether the
/// remainder leaves the endpoint ambiguous. Construct via [`Self::from_env`] at
/// a boundary, or literally in tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EndpointInputs {
    /// Hostname (`uname -n`). Weak on its own — two terminals share a host.
    pub host: Option<String>,
    /// OS process id of the host agent.
    pub pid: Option<u32>,
    /// Process start token (epoch secs or boot-relative); disambiguates pid reuse.
    pub process_start: Option<String>,
    /// Controlling tty path, e.g. `/dev/ttys003`.
    pub tty: Option<String>,
    /// `TERM_SESSION_ID` (Terminal.app / iTerm) — stable per visible terminal.
    pub term_session_id: Option<String>,
    /// tmux server socket path (`tmux display -p '#{socket_path}'`).
    pub tmux_socket: Option<String>,
    /// tmux session name.
    pub tmux_session: Option<String>,
    /// tmux window index.
    pub tmux_window: Option<String>,
    /// tmux pane id (`%N`) — the stable addressable place inside tmux.
    pub tmux_pane: Option<String>,
    /// Rally-managed session id (a `rally run` backend session).
    pub managed_session_id: Option<String>,
    /// Stable parent-exported identity without a managed transport claim.
    pub parent_session_id: Option<String>,
    /// Cloud provider (e.g. `github-actions`, `fly`, `modal`).
    pub cloud_provider: Option<String>,
    /// Cloud job/run id.
    pub cloud_job_id: Option<String>,
}

/// Result of resolving raw signals into a stable endpoint id.
///
/// `ambiguous` is true when the signals are too weak to distinguish this
/// runtime from a sibling on the same host (e.g. host-only, no pid/tty/pane).
/// Agents must not silently guess in that case — surface it, exactly as
/// `whoami` does for multiple ptyd sockets.
#[derive(Clone, Debug, PartialEq, Eq, JsonSchema, Serialize, Deserialize)]
pub(crate) struct EndpointResolution {
    pub endpoint_id: String,
    /// Which signal class won the precedence contest (for human trust + debugging).
    pub source: EndpointSource,
    pub ambiguous: bool,
}

/// The signal class that determined an [`EndpointResolution`], highest-fidelity first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, JsonSchema, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EndpointSource {
    Cloud,
    Managed,
    Parent,
    Tmux,
    Terminal,
    Process,
    /// Host-only or empty — cannot distinguish sibling runtimes.
    HostOnly,
    /// Back-filled for a legacy event that carried only `tool`.
    Legacy,
}

/// The guarantee an active adapter can truthfully make for one coordination
/// capability. These levels describe observed/wired behavior, not product
/// aspiration: an installed command that the host never invokes is advisory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, JsonSchema, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CapabilityLevel {
    Enforced,
    Advisory,
    Unmanaged,
}

/// Host-neutral capability handshake carried by a session lease.
///
/// Every field is explicit so a caller never infers write blocking from mere
/// visibility, or live delivery from a successful ledger enqueue.
#[derive(Clone, Debug, PartialEq, Eq, JsonSchema, Serialize, Deserialize)]
pub(crate) struct SessionCapabilities {
    pub identity: CapabilityLevel,
    pub visibility: CapabilityLevel,
    pub blocking: CapabilityLevel,
    pub atomic_claims: CapabilityLevel,
    pub lifecycle_close: CapabilityLevel,
    pub delivery: CapabilityLevel,
}

impl SessionCapabilities {
    /// Resolve the active contract for one adapter invocation.
    ///
    /// Claude Code, Cursor, and Gemini have host-native deny responses. Codex
    /// deliberately does not: its current hook contract rejects those fields,
    /// so strict mode remains advisory there. The other switches are supplied
    /// by the adapter only after it has actually wired the corresponding path.
    pub(crate) fn for_adapter(
        adapter: &str,
        strict: bool,
        native_hook: bool,
        lifecycle_close: bool,
        live_delivery: bool,
    ) -> Self {
        let adapter = adapter.trim().to_ascii_lowercase();
        let host_can_block = matches!(
            adapter.as_str(),
            "claude" | "claude_code" | "cursor" | "gemini" | "gemini-cli" | "antigravity" | "agy"
        );
        let blocking = if native_hook && strict && host_can_block {
            CapabilityLevel::Enforced
        } else if native_hook {
            CapabilityLevel::Advisory
        } else {
            CapabilityLevel::Unmanaged
        };
        Self {
            identity: CapabilityLevel::Enforced,
            visibility: CapabilityLevel::Enforced,
            blocking,
            atomic_claims: if native_hook {
                CapabilityLevel::Enforced
            } else {
                CapabilityLevel::Unmanaged
            },
            lifecycle_close: if lifecycle_close {
                CapabilityLevel::Enforced
            } else {
                CapabilityLevel::Advisory
            },
            delivery: if live_delivery {
                CapabilityLevel::Enforced
            } else {
                CapabilityLevel::Advisory
            },
        }
    }

    pub(crate) fn evidence_markers(&self) -> Vec<String> {
        let level = |value: CapabilityLevel| match value {
            CapabilityLevel::Enforced => "enforced",
            CapabilityLevel::Advisory => "advisory",
            CapabilityLevel::Unmanaged => "unmanaged",
        };
        vec![
            "protocol:session_capabilities=v1".to_string(),
            format!("capability:identity={}", level(self.identity)),
            format!("capability:visibility={}", level(self.visibility)),
            format!("capability:blocking={}", level(self.blocking)),
            format!("capability:atomic_claims={}", level(self.atomic_claims)),
            format!("capability:lifecycle_close={}", level(self.lifecycle_close)),
            format!("capability:delivery={}", level(self.delivery)),
        ]
    }
}

/// Lease returned by `rally session ensure`. `raw_session_id` is the value a
/// parent exports; `session_id` is the normalized durable ledger identity.
#[derive(Clone, Debug, PartialEq, Eq, JsonSchema, Serialize, Deserialize)]
pub(crate) struct SessionLease {
    pub raw_session_id: String,
    pub session_id: String,
    pub endpoint_id: String,
    pub tool: String,
    pub adapter: String,
    pub reused: bool,
    pub capabilities: SessionCapabilities,
}

/// Derive a stable, structured `endpoint_id` from runtime signals.
///
/// Precedence (a higher-fidelity signal always wins so the same physical place
/// maps to the same id regardless of which weaker signals are also present):
/// cloud job → managed pane → parent lease → tmux pane → terminal session/tty → local process.
/// Falls back to `host:` (ambiguous) and finally `unknown` (ambiguous).
///
/// Pure: no env, no clock, no filesystem.
pub(crate) fn derive_endpoint(inputs: &EndpointInputs) -> EndpointResolution {
    let seg = |s: &Option<String>| s.as_deref().map(sanitize_segment).filter(|s| !s.is_empty());

    if let (Some(provider), Some(job)) = (seg(&inputs.cloud_provider), seg(&inputs.cloud_job_id)) {
        return EndpointResolution {
            endpoint_id: format!("cloud:{provider}:{job}"),
            source: EndpointSource::Cloud,
            ambiguous: false,
        };
    }
    if let Some(managed) = seg(&inputs.managed_session_id) {
        return EndpointResolution {
            endpoint_id: format!("managed:{managed}"),
            source: EndpointSource::Managed,
            ambiguous: false,
        };
    }
    if let Some(parent) = seg(&inputs.parent_session_id) {
        return EndpointResolution {
            endpoint_id: format!("parent:{parent}"),
            source: EndpointSource::Parent,
            ambiguous: false,
        };
    }
    if let Some(pane) = seg(&inputs.tmux_pane) {
        // socket+session+window+pane is the fully-qualified place; pane alone is
        // already unique within a server but we keep the lineage when present.
        let server = seg(&inputs.tmux_socket);
        let session = seg(&inputs.tmux_session);
        let mut id = String::from("tmux:");
        for part in [server, session, seg(&inputs.tmux_window)]
            .into_iter()
            .flatten()
        {
            id.push_str(&part);
            id.push(':');
        }
        id.push_str(&pane);
        return EndpointResolution {
            endpoint_id: id,
            source: EndpointSource::Tmux,
            ambiguous: false,
        };
    }
    if let Some(term) = seg(&inputs.term_session_id).or_else(|| seg(&inputs.tty)) {
        let host = seg(&inputs.host);
        let endpoint_id = match host {
            Some(h) => format!("term:{h}:{term}"),
            None => format!("term:{term}"),
        };
        return EndpointResolution {
            endpoint_id,
            source: EndpointSource::Terminal,
            ambiguous: false,
        };
    }
    if let Some(pid) = inputs.pid {
        let host = seg(&inputs.host).unwrap_or_else(|| "localhost".to_string());
        let start = seg(&inputs.process_start);
        let endpoint_id = match start {
            Some(s) => format!("proc:{host}:{pid}:{s}"),
            // pid without a start token is reuse-ambiguous across the host's
            // lifetime, but still distinguishes concurrently-live processes.
            None => format!("proc:{host}:{pid}"),
        };
        // Concurrently-live pids are distinct; pid reuse across the host's
        // lifetime is the only residual aliasing and is out of scope here.
        return EndpointResolution {
            endpoint_id,
            source: EndpointSource::Process,
            ambiguous: false,
        };
    }
    if let Some(host) = seg(&inputs.host) {
        return EndpointResolution {
            endpoint_id: format!("host:{host}"),
            source: EndpointSource::HostOnly,
            ambiguous: true,
        };
    }
    EndpointResolution {
        endpoint_id: "unknown".to_string(),
        source: EndpointSource::HostOnly,
        ambiguous: true,
    }
}

/// A layered, live session identity. `session_id` is the lease handle that
/// every durable write should carry as `from_session_id`.
#[derive(Clone, Debug, PartialEq, Eq, JsonSchema, Serialize, Deserialize)]
pub(crate) struct ProtocolSessionIdentity {
    /// Fresh live lease on the endpoint. Use as `from_session_id` on writes.
    pub session_id: String,
    /// Stable-ish addressable place. Survives across session leases.
    pub endpoint_id: String,
    /// Host family: `claude_code`, `codex`, `cursor`, `ci`, …
    pub tool_type: String,
    /// Logical persona/subagent inside the session (optional precision).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor_id: Option<String>,
    /// Human/service/agent principal behind the session (privileged actions).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal_id: Option<String>,
    /// Human-legible name for operator trust ("Claude audit in tmux %2").
    pub legible_name: String,
    /// True when synthesized for a legacy `tool`-only event, not a live lease.
    pub legacy: bool,
    /// Whether the endpoint could not be distinguished from siblings.
    pub ambiguous: bool,
}

impl ProtocolSessionIdentity {
    /// Mint a live identity from a resolved endpoint plus a **lease token**.
    ///
    /// The lease token (process start, a uuid, or a monotonic nonce) is what
    /// makes a restart on the *same* endpoint a *new* session while preserving
    /// `endpoint_id` lineage. Callers must pass a token that changes per live
    /// runtime; this function never invents one (keeps it pure/testable).
    pub(crate) fn mint(
        endpoint: &EndpointResolution,
        tool_type: &str,
        lease_token: &str,
        actor_id: Option<&str>,
        principal_id: Option<&str>,
    ) -> Self {
        let tool_type = sanitize_segment(tool_type);
        let lease = sanitize_segment(lease_token);
        let session_id = format!("sess:{}#{}", endpoint.endpoint_id, lease);
        let legible_name = legible_name(&tool_type, actor_id, endpoint);
        Self {
            session_id,
            endpoint_id: endpoint.endpoint_id.clone(),
            tool_type,
            actor_id: actor_id.map(str::to_string).filter(|s| !s.is_empty()),
            principal_id: principal_id.map(str::to_string).filter(|s| !s.is_empty()),
            legible_name,
            legacy: false,
            ambiguous: endpoint.ambiguous,
        }
    }

    /// Synthesize a stable identity for a legacy event carrying only `tool`
    /// (e.g. `"codex:01"` or `"claude_code"`). Namespaced `legacy:` so it never
    /// collides with a live lease, and flagged [`is_legacy`](Self::is_legacy).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn from_legacy_tool(tool: &str) -> Self {
        let raw = tool.trim();
        let (tool_type, actor) = match raw.split_once(':') {
            Some((t, a)) if !a.is_empty() => (t, Some(a)),
            _ => (raw, None),
        };
        let tool_type = sanitize_segment(tool_type);
        let actor_seg = actor.map(sanitize_segment).filter(|s| !s.is_empty());
        let endpoint_id = match &actor_seg {
            Some(a) => format!("legacy:{tool_type}:{a}"),
            None => format!("legacy:{tool_type}"),
        };
        let legible_name = format!("{raw} (legacy, pre-session-identity)");
        Self {
            session_id: format!("sess:{endpoint_id}"),
            endpoint_id,
            tool_type,
            actor_id: actor_seg,
            principal_id: None,
            legible_name,
            legacy: true,
            ambiguous: false,
        }
    }

    /// Build the normalized identity used by a parent-exported managed lease.
    pub(crate) fn from_managed_lease(raw_session_id: &str, tool: &str) -> Self {
        let endpoint = derive_endpoint(&EndpointInputs {
            managed_session_id: Some(raw_session_id.to_string()),
            ..Default::default()
        });
        let (tool_type, actor) = tool
            .split_once(':')
            .map_or((tool, None), |(kind, actor)| (kind, Some(actor)));
        Self::mint(&endpoint, tool_type, "live", actor, None)
    }

    /// Resolve a parent lease consistently with child CLI invocations. Only
    /// the explicit managed launch marker selects the managed namespace.
    pub(crate) fn from_parent_lease(raw_session_id: &str, tool: &str) -> Self {
        let mut inputs = EndpointInputs::default();
        if managed_mode_for_lease(raw_session_id).is_some() {
            inputs.managed_session_id = Some(raw_session_id.to_string());
        } else {
            inputs.parent_session_id = Some(raw_session_id.to_string());
        }
        let endpoint = derive_endpoint(&inputs);
        let (kind, actor) = tool
            .split_once(':')
            .map_or((tool, None), |(kind, actor)| (kind, Some(actor)));
        Self::mint(&endpoint, kind, "live", actor, None)
    }

    /// True when this identity was back-filled from a legacy `tool`-only event.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_legacy(&self) -> bool {
        self.legacy
    }

    /// `from_session_id` value to stamp on a durable write originating here.
    /// Named for the protocol field it yields (not a constructor); the &self
    /// getter convention is intentional.
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn from_session_id(&self) -> &str {
        &self.session_id
    }

    /// Two identities are the **same live runtime** iff their session leases match.
    /// Same endpoint + different lease = same place, different session (a restart).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn same_runtime(&self, other: &Self) -> bool {
        self.session_id == other.session_id
    }

    /// Two identities share an **endpoint lineage** (same physical place across
    /// restarts) even when they are distinct sessions.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn same_endpoint(&self, other: &Self) -> bool {
        self.endpoint_id == other.endpoint_id
    }
}

/// Build the operator-facing legible name. The stable machine id handles
/// routing; this handles human trust.
fn legible_name(tool_type: &str, actor_id: Option<&str>, endpoint: &EndpointResolution) -> String {
    let display_tool = match tool_type {
        "claude_code" => "Claude",
        "codex" => "Codex",
        "antigravity" | "agy" => "Antigravity",
        "gemini" => "Gemini",
        other => other,
    };
    let place = match endpoint.source {
        EndpointSource::Tmux | EndpointSource::Terminal => format!("in {}", endpoint.endpoint_id),
        EndpointSource::Parent => format!("in parent session {}", endpoint.endpoint_id),
        EndpointSource::Managed => format!("in managed {}", endpoint.endpoint_id),
        EndpointSource::Cloud => format!("on {}", endpoint.endpoint_id),
        EndpointSource::Process => format!("as {}", endpoint.endpoint_id),
        EndpointSource::HostOnly => format!("on {} (ambiguous)", endpoint.endpoint_id),
        EndpointSource::Legacy => "(legacy)".to_string(),
    };
    match actor_id.map(str::trim).filter(|a| !a.is_empty()) {
        Some(actor) => format!("{display_tool} {actor} {place}"),
        None => format!("{display_tool} {place}"),
    }
}

/// Keep lifecycle exports and runtime derivation on the same launch marker.
pub(crate) fn managed_mode_for_lease(raw_session_id: &str) -> Option<String> {
    let mode = std::env::var("RALLY_MANAGED_SESSION_MODE").ok()?;
    (matches!(mode.as_str(), "task" | "persistent")
        && std::env::var("RALLY_SESSION_ID").as_deref() == Ok(raw_session_id))
    .then_some(mode)
}

impl EndpointInputs {
    /// Boundary constructor: read env + process metadata once. This is the only
    /// impure surface; the derivation it feeds is pure. Kept out of unit tests.
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn from_env() -> Self {
        use std::env;
        let nonempty = |v: Result<String, env::VarError>| v.ok().filter(|s| !s.is_empty());
        let raw_session = nonempty(env::var("RALLY_SESSION_ID"));
        // Antigravity spawns each shell tool call in a fresh subshell without
        // persisting `export RALLY_SESSION_ID`, but always injects a stable
        // per-conversation `ANTIGRAVITY_CONVERSATION_ID`. Fall back to it as an
        // ordinary parent lease so claims remain releasable across tool calls.
        let antigravity_session = nonempty(env::var("ANTIGRAVITY_CONVERSATION_ID"));
        // `session ensure` and ordinary onboarding also export RALLY_SESSION_ID.
        // Identity is not proof that a terminal runner exists. Older managed
        // children already carry this marker; unknown modes remain external.
        let managed = raw_session
            .as_deref()
            .and_then(managed_mode_for_lease)
            .is_some();
        Self {
            host: nonempty(env::var("HOSTNAME")).or_else(|| {
                std::process::Command::new("hostname")
                    .output()
                    .ok()
                    .and_then(|o| String::from_utf8(o.stdout).ok())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            }),
            pid: Some(std::process::id()),
            process_start: None,
            tty: nonempty(env::var("TTY")),
            term_session_id: nonempty(env::var("TERM_SESSION_ID")),
            tmux_socket: None,
            tmux_session: None,
            tmux_window: None,
            tmux_pane: nonempty(env::var("TMUX_PANE")),
            managed_session_id: raw_session.clone().filter(|_| managed),
            parent_session_id: raw_session.filter(|_| !managed).or(antigravity_session),
            cloud_provider: if env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
                Some("github-actions".to_string())
            } else {
                None
            },
            cloud_job_id: nonempty(env::var("GITHUB_RUN_ID")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_lease_is_stable_but_distinct_from_managed_runner() {
        let parent = EndpointInputs {
            parent_session_id: Some("gui-a".into()),
            pid: Some(100),
            ..Default::default()
        };
        let next_child = EndpointInputs {
            pid: Some(200),
            ..parent.clone()
        };
        assert_eq!(derive_endpoint(&parent), derive_endpoint(&next_child));
        assert_eq!(derive_endpoint(&parent).endpoint_id, "parent:gui-a");
        let managed = EndpointInputs {
            managed_session_id: Some("gui-a".into()),
            ..parent
        };
        assert_eq!(derive_endpoint(&managed).endpoint_id, "managed:gui-a");
        assert_ne!(derive_endpoint(&managed), derive_endpoint(&next_child));
    }

    fn proc_inputs(host: &str, pid: u32, start: &str) -> EndpointInputs {
        EndpointInputs {
            host: Some(host.to_string()),
            pid: Some(pid),
            process_start: Some(start.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn two_claude_sessions_are_distinguishable() {
        // Two interactive Claudes on the same host, different terminals.
        let a = EndpointInputs {
            term_session_id: Some("AAAA-1111".into()),
            host: Some("ws.local".into()),
            ..Default::default()
        };
        let b = EndpointInputs {
            term_session_id: Some("BBBB-2222".into()),
            host: Some("ws.local".into()),
            ..Default::default()
        };
        let ida =
            ProtocolSessionIdentity::mint(&derive_endpoint(&a), "claude_code", "L1", None, None);
        let idb =
            ProtocolSessionIdentity::mint(&derive_endpoint(&b), "claude_code", "L1", None, None);
        assert_ne!(ida.session_id, idb.session_id, "two Claudes must differ");
        assert_ne!(ida.endpoint_id, idb.endpoint_id);
        assert_eq!(ida.tool_type, "claude_code");
        assert!(!ida.same_runtime(&idb));
        assert_ne!(ida.legible_name, idb.legible_name);
    }

    #[test]
    fn claude_and_codex_on_same_pane_differ_by_tool() {
        let ep = derive_endpoint(&EndpointInputs {
            tmux_pane: Some("%7".into()),
            tmux_session: Some("work".into()),
            ..Default::default()
        });
        let claude = ProtocolSessionIdentity::mint(&ep, "claude_code", "L1", None, None);
        let codex = ProtocolSessionIdentity::mint(&ep, "codex", "L2", None, None);
        assert_ne!(claude.session_id, codex.session_id);
        assert!(
            claude.same_endpoint(&codex),
            "same pane = same endpoint lineage"
        );
        assert!(!claude.same_runtime(&codex));
    }

    #[test]
    fn pane_restart_keeps_endpoint_changes_session() {
        let inputs = EndpointInputs {
            tmux_socket: Some("/tmp/tmux-501/default".into()),
            tmux_session: Some("main".into()),
            tmux_window: Some("0".into()),
            tmux_pane: Some("%2".into()),
            ..Default::default()
        };
        let ep = derive_endpoint(&inputs);
        let before =
            ProtocolSessionIdentity::mint(&ep, "claude_code", "lease-1700000000", None, None);
        // Same pane, the agent process restarts → new lease token.
        let after =
            ProtocolSessionIdentity::mint(&ep, "claude_code", "lease-1700009999", None, None);
        assert_eq!(
            before.endpoint_id, after.endpoint_id,
            "endpoint lineage stable"
        );
        assert_ne!(
            before.session_id, after.session_id,
            "restart = new session lease"
        );
        assert!(before.same_endpoint(&after));
        assert!(!before.same_runtime(&after));
    }

    #[test]
    fn capability_handshake_matches_each_supported_host_contract() {
        let cases = [
            ("claude", CapabilityLevel::Enforced),
            ("claude_code", CapabilityLevel::Enforced),
            ("cursor", CapabilityLevel::Enforced),
            ("gemini", CapabilityLevel::Enforced),
            ("gemini-cli", CapabilityLevel::Enforced),
            ("antigravity", CapabilityLevel::Enforced),
            ("agy", CapabilityLevel::Enforced),
            ("codex", CapabilityLevel::Advisory),
            ("generic-shell", CapabilityLevel::Advisory),
        ];
        for (adapter, expected_blocking) in cases {
            let capabilities = SessionCapabilities::for_adapter(adapter, true, true, true, true);
            assert_eq!(
                capabilities.blocking, expected_blocking,
                "incorrect blocking guarantee for {adapter}"
            );
            assert_eq!(capabilities.atomic_claims, CapabilityLevel::Enforced);
            assert_eq!(capabilities.lifecycle_close, CapabilityLevel::Enforced);
            assert_eq!(capabilities.delivery, CapabilityLevel::Enforced);
        }

        let unmanaged =
            SessionCapabilities::for_adapter("generic-shell", true, false, false, false);
        assert_eq!(unmanaged.identity, CapabilityLevel::Enforced);
        assert_eq!(unmanaged.visibility, CapabilityLevel::Enforced);
        assert_eq!(unmanaged.blocking, CapabilityLevel::Unmanaged);
        assert_eq!(unmanaged.atomic_claims, CapabilityLevel::Unmanaged);
        assert_eq!(unmanaged.lifecycle_close, CapabilityLevel::Advisory);
        assert_eq!(unmanaged.delivery, CapabilityLevel::Advisory);
    }

    #[test]
    fn managed_lease_is_stable_for_children_and_changes_on_restart() {
        let first = ProtocolSessionIdentity::from_managed_lease("lease-a", "codex:01");
        let child = ProtocolSessionIdentity::from_managed_lease("lease-a", "codex:01");
        let restarted = ProtocolSessionIdentity::from_managed_lease("lease-b", "codex:01");
        assert_eq!(first.session_id, child.session_id);
        assert_ne!(first.session_id, restarted.session_id);
        assert_ne!(first.endpoint_id, restarted.endpoint_id);
    }

    #[test]
    fn endpoint_precedence_orders_high_fidelity_first() {
        // Every signal present: cloud wins.
        let all = EndpointInputs {
            host: Some("h".into()),
            pid: Some(9),
            process_start: Some("s".into()),
            tty: Some("/dev/ttys003".into()),
            term_session_id: Some("T".into()),
            tmux_pane: Some("%1".into()),
            managed_session_id: Some("m".into()),
            cloud_provider: Some("fly".into()),
            cloud_job_id: Some("job9".into()),
            ..Default::default()
        };
        assert_eq!(derive_endpoint(&all).source, EndpointSource::Cloud);
        // Drop cloud → managed wins, etc.
        let no_cloud = EndpointInputs {
            cloud_provider: None,
            cloud_job_id: None,
            ..all.clone()
        };
        assert_eq!(derive_endpoint(&no_cloud).source, EndpointSource::Managed);
        let no_managed = EndpointInputs {
            managed_session_id: None,
            ..no_cloud.clone()
        };
        assert_eq!(derive_endpoint(&no_managed).source, EndpointSource::Tmux);
        let no_tmux = EndpointInputs {
            tmux_pane: None,
            ..no_managed.clone()
        };
        assert_eq!(derive_endpoint(&no_tmux).source, EndpointSource::Terminal);
        let no_term = EndpointInputs {
            tty: None,
            term_session_id: None,
            ..no_tmux.clone()
        };
        assert_eq!(derive_endpoint(&no_term).source, EndpointSource::Process);
    }

    #[test]
    fn host_only_is_ambiguous() {
        let r = derive_endpoint(&EndpointInputs {
            host: Some("shared.local".into()),
            ..Default::default()
        });
        assert_eq!(r.source, EndpointSource::HostOnly);
        assert!(
            r.ambiguous,
            "host alone cannot distinguish sibling terminals"
        );
        let id = ProtocolSessionIdentity::mint(&r, "claude_code", "L1", None, None);
        assert!(id.ambiguous);
        assert!(id.legible_name.contains("ambiguous"));
    }

    #[test]
    fn empty_inputs_resolve_to_ambiguous_unknown() {
        let r = derive_endpoint(&EndpointInputs::default());
        assert_eq!(r.endpoint_id, "unknown");
        assert!(r.ambiguous);
    }

    #[test]
    fn from_session_id_is_the_lease() {
        let id = ProtocolSessionIdentity::mint(
            &derive_endpoint(&proc_inputs("h", 42, "1700")),
            "codex",
            "lease",
            Some("worker"),
            Some("svc-ci"),
        );
        assert_eq!(id.from_session_id(), id.session_id);
        assert!(id.session_id.starts_with("sess:proc:h:42:1700#"));
        assert_eq!(id.actor_id.as_deref(), Some("worker"));
        assert_eq!(id.principal_id.as_deref(), Some("svc-ci"));
    }

    #[test]
    fn legacy_tool_back_fill_is_stable_and_flagged() {
        let a = ProtocolSessionIdentity::from_legacy_tool("codex:01");
        let b = ProtocolSessionIdentity::from_legacy_tool("codex:01");
        assert_eq!(a, b, "legacy synthesis is deterministic");
        assert!(a.is_legacy());
        assert_eq!(a.tool_type, "codex");
        assert_eq!(a.actor_id.as_deref(), Some("01"));
        assert!(a.endpoint_id.starts_with("legacy:"));
        // A bare tool with no actor.
        let bare = ProtocolSessionIdentity::from_legacy_tool("claude_code");
        assert!(bare.is_legacy());
        assert_eq!(bare.tool_type, "claude_code");
        assert_eq!(bare.actor_id, None);
        // Legacy never collides with a live lease for the same logical tool.
        let live = ProtocolSessionIdentity::mint(
            &derive_endpoint(&proc_inputs("h", 1, "t")),
            "codex",
            "L1",
            Some("01"),
            None,
        );
        assert_ne!(a.session_id, live.session_id);
        assert_ne!(a.endpoint_id, live.endpoint_id);
    }

    #[test]
    fn sanitize_collapses_unsafe_runs() {
        assert_eq!(sanitize_segment("Foo Bar//Baz"), "foo-bar-baz");
        assert_eq!(sanitize_segment("  a:b#c  "), "a-b-c");
        assert_eq!(
            sanitize_segment("keep.dash-under_score"),
            "keep.dash-under_score"
        );
        assert_eq!(sanitize_segment("///"), "");
    }

    #[test]
    fn ids_are_charset_safe() {
        let id = ProtocolSessionIdentity::mint(
            &derive_endpoint(&EndpointInputs {
                term_session_id: Some("w3C session/ID!".into()),
                ..Default::default()
            }),
            "claude code",
            "lease token!",
            None,
            None,
        );
        // session_id is composed only of our structural separators + safe chars.
        assert!(
            id.session_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '#' | '.' | '-' | '_'))
        );
    }
}
