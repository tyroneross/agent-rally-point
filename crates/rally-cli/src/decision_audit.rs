// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Audit trail for decisions an agent made on its own to keep work moving.
//!
//! Who made a decision is decided by Rally, not by the caller. `rally say
//! decision` stamps every decision with a reserved `origin:` evidence entry
//! read from the calling process (see [`crate::origin`]). This view lists the
//! decisions stamped `agent`.
//!
//! ```text
//! agent's choice : kind=decision  evidence has origin:agent
//! review         : kind=decision  ref=<that event id>
//!                  status=user-confirmed | user-overturned | user-amended
//! ```
//!
//! A review counts as the user's own input only when it is stamped
//! `origin:operator`, which means the user typed it at a terminal. A review an
//! agent wrote on the user's behalf is reported as `relayed-…` and the decision
//! stays in the unreviewed queue. The choice and the review stay separate
//! facts, and the highest-seq review wins.
//!
//! Decisions written before the stamp existed count as agent-made only when
//! they carry the `agent-decided` status.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::origin::stamped_agent;
use crate::retraction::retracted_ids;
use crate::store::{Fact, FactKind};

/// Status that marks an agent-made decision on facts older than the stamp.
pub(crate) const AGENT_DECIDED: &str = "agent-decided";

/// Review statuses with the state reported for an operator-typed review and
/// for one an agent relayed.
const REVIEWS: [(&str, &str, &str); 3] = [
    ("user-confirmed", "confirmed", "relayed-confirmed"),
    ("user-overturned", "overturned", "relayed-overturned"),
    ("user-amended", "amended", "relayed-amended"),
];

/// One agent-made decision with its latest review, if any.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct AgentDecision {
    /// `unreviewed`; `confirmed`, `overturned` or `amended` when the user
    /// typed the review; the same words prefixed `relayed-` when an agent
    /// wrote it for them.
    pub(crate) review_state: &'static str,
    /// True only when the review is stamped `origin:operator`.
    pub(crate) reviewed_by_user: bool,
    pub(crate) decision: Fact,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) review: Option<Fact>,
}

fn review_kind(fact: &Fact) -> Option<&'static (&'static str, &'static str, &'static str)> {
    let status = fact.status.as_deref()?;
    fact.ref_id.as_ref()?;
    REVIEWS.iter().find(|(name, _, _)| *name == status)
}

fn typed_by_user(fact: &Fact) -> bool {
    stamped_agent(&fact.evidence) == Some(false)
}

fn agent_made(fact: &Fact) -> bool {
    if fact.tool.as_deref() == Some("rally") || review_kind(fact).is_some() {
        return false;
    }
    match stamped_agent(&fact.evidence) {
        Some(agent) => agent,
        None => fact.status.as_deref() == Some(AGENT_DECIDED),
    }
}

/// Agent-made decisions in ledger order, oldest first. Retracted decisions and
/// retracted reviews are left out. `unreviewed_only` keeps every decision the
/// user has not reviewed in their own hand.
pub(crate) fn agent_decisions(facts: &[Fact], unreviewed_only: bool) -> Vec<AgentDecision> {
    let retracted = retracted_ids(facts);
    let live = |f: &&Fact| f.kind == FactKind::Decision && !retracted.contains(&f.event_id);
    let mut reviews: BTreeMap<&str, &Fact> = BTreeMap::new();
    for fact in facts.iter().filter(live) {
        if let (Some(target), Some(_)) = (fact.ref_id.as_deref(), review_kind(fact)) {
            // A review the user typed outranks any relayed one. Among equals
            // the newest wins.
            let better = reviews.get(target).is_none_or(|seen| {
                (typed_by_user(fact), fact.seq) >= (typed_by_user(seen), seen.seq)
            });
            if better {
                reviews.insert(target, fact);
            }
        }
    }
    let mut rows: Vec<AgentDecision> = facts
        .iter()
        .filter(live)
        .filter(|f| agent_made(f))
        .map(|decision| {
            let review = reviews.get(decision.event_id.as_str()).copied();
            let reviewed_by_user = review.is_some_and(typed_by_user);
            let review_state = match review.and_then(review_kind) {
                Some((_, typed, _)) if reviewed_by_user => *typed,
                Some((_, _, relayed)) => *relayed,
                None => "unreviewed",
            };
            AgentDecision {
                review_state,
                reviewed_by_user,
                decision: decision.clone(),
                review: review.cloned(),
            }
        })
        .filter(|row| !unreviewed_only || !row.reviewed_by_user)
        .collect();
    rows.sort_by_key(|row| row.decision.seq);
    rows
}

/// Decisions the user has not reviewed in their own hand.
pub(crate) fn pending(rows: &[AgentDecision]) -> usize {
    rows.iter().filter(|r| !r.reviewed_by_user).count()
}

/// One line per decision for text mode.
pub(crate) fn text(rows: &[AgentDecision]) -> String {
    let mut out = format!(
        "agent-made decisions {} (not reviewed by the user {})",
        rows.len(),
        pending(rows)
    );
    for row in rows {
        let d = &row.decision;
        out.push_str(&format!(
            "\n{} {} {} {} · {}",
            row.review_state,
            d.event_id,
            d.tool.as_deref().unwrap_or("unknown"),
            d.created_at,
            d.subject
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::origin::Origin;

    fn agent() -> String {
        Origin::Agent("CLAUDECODE".into()).evidence()
    }
    fn operator() -> String {
        Origin::Operator.evidence()
    }

    fn decision(
        id: &str,
        seq: i64,
        status: Option<&str>,
        ref_id: Option<&str>,
        stamp: Option<String>,
    ) -> Fact {
        Fact {
            event_id: id.to_string(),
            seq,
            kind: FactKind::Decision,
            tool: Some("codex:01".to_string()),
            subject: format!("subject {id}"),
            status: status.map(str::to_string),
            ref_id: ref_id.map(str::to_string),
            evidence: stamp.into_iter().collect(),
            ..Fact::default()
        }
    }

    fn states(rows: &[AgentDecision]) -> Vec<(&str, &str)> {
        rows.iter()
            .map(|r| (r.decision.event_id.as_str(), r.review_state))
            .collect()
    }

    #[test]
    fn the_stamp_decides_who_made_a_decision_whatever_its_status_says() {
        let facts = vec![
            // Stamped agent: listed even though it claims to be binding.
            decision("a", 1, Some("binding"), None, Some(agent())),
            // Stamped operator: never listed, even if it says agent-decided.
            decision("u", 2, Some(AGENT_DECIDED), None, Some(operator())),
            // Older facts have no stamp: the status is the only signal.
            decision("old", 3, Some(AGENT_DECIDED), None, None),
            decision("plain", 4, Some("binding"), None, None),
        ];
        assert_eq!(
            states(&agent_decisions(&facts, false)),
            [("a", "unreviewed"), ("old", "unreviewed")]
        );
        let mut system = decision("sys", 5, None, None, Some(agent()));
        system.tool = Some("rally".to_string());
        assert!(agent_decisions(&[system], false).is_empty());
    }

    #[test]
    fn only_a_review_the_user_typed_clears_the_queue() {
        let facts = vec![
            decision("a", 1, None, None, Some(agent())),
            decision("b", 2, None, None, Some(agent())),
            decision("c", 3, None, None, Some(agent())),
            // An agent says the user agreed: reported, but not counted.
            decision("ra", 4, Some("user-confirmed"), Some("a"), Some(agent())),
            // The user typed this one. A later relayed review cannot outrank it.
            decision(
                "rb",
                5,
                Some("user-overturned"),
                Some("b"),
                Some(operator()),
            ),
            decision("rb2", 6, Some("user-confirmed"), Some("b"), Some(agent())),
            // A reply that is not a review is an agent-made decision itself.
            decision("n", 7, Some("binding"), Some("c"), Some(agent())),
        ];
        let all = agent_decisions(&facts, false);
        assert_eq!(
            states(&all),
            [
                ("a", "relayed-confirmed"),
                ("b", "overturned"),
                ("c", "unreviewed"),
                ("n", "unreviewed")
            ]
        );
        assert_eq!(all[1].review.as_ref().unwrap().event_id, "rb");
        assert!(all[1].reviewed_by_user && !all[0].reviewed_by_user);
        assert_eq!(pending(&all), 3);
        assert_eq!(
            states(&agent_decisions(&facts, true)),
            [
                ("a", "relayed-confirmed"),
                ("c", "unreviewed"),
                ("n", "unreviewed")
            ]
        );
        assert!(text(&all).starts_with("agent-made decisions 4 (not reviewed by the user 3)"));
    }

    #[test]
    fn retracted_decisions_and_reviews_do_not_count() {
        let retract = |id: &str, seq, target: &str| Fact {
            event_id: id.to_string(),
            seq,
            kind: FactKind::Artifact,
            subject: format!("retract: {target}"),
            ref_id: Some(target.to_string()),
            ..Fact::default()
        };
        let facts = vec![
            decision("a", 1, None, None, Some(agent())),
            decision("b", 2, None, None, Some(agent())),
            decision("r", 3, Some("user-confirmed"), Some("b"), Some(operator())),
            retract("x1", 4, "a"),
            retract("x2", 5, "r"),
        ];
        assert_eq!(
            states(&agent_decisions(&facts, false)),
            [("b", "unreviewed")]
        );
    }
}
