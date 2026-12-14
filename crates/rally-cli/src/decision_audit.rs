// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Audit trail for decisions an agent made on its own to keep work moving.
//!
//! No new wire field. Two existing `decision` fact fields carry the record:
//!
//! ```text
//! agent's choice : kind=decision  status=agent-decided
//! user's review  : kind=decision  ref=<that event id>
//!                  status=user-confirmed | user-overturned | user-amended
//! ```
//!
//! The agent's choice and the user's review stay separate facts, so the log
//! shows who decided what and when. A review never edits the original. The
//! highest-seq review wins when a decision is reviewed more than once.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::retraction::retracted_ids;
use crate::store::{Fact, FactKind};

/// Status an agent sets when it chose without asking the user.
pub(crate) const AGENT_DECIDED: &str = "agent-decided";

/// Review statuses, each paired with the state the audit view reports.
const REVIEWS: [(&str, &str); 3] = [
    ("user-confirmed", "confirmed"),
    ("user-overturned", "overturned"),
    ("user-amended", "amended"),
];

/// One agent-made decision with the user's latest review, if any.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct AgentDecision {
    /// `unreviewed`, `confirmed`, `overturned` or `amended`.
    pub(crate) review_state: &'static str,
    pub(crate) decision: Fact,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) review: Option<Fact>,
}

fn review_state(fact: &Fact) -> Option<&'static str> {
    let status = fact.status.as_deref()?;
    REVIEWS
        .iter()
        .find(|(name, _)| *name == status)
        .map(|(_, state)| *state)
}

/// Agent-made decisions in ledger order, oldest first. Retracted decisions and
/// retracted reviews are left out. `unreviewed_only` keeps the review queue.
pub(crate) fn agent_decisions(facts: &[Fact], unreviewed_only: bool) -> Vec<AgentDecision> {
    let retracted = retracted_ids(facts);
    let live = |f: &&Fact| f.kind == FactKind::Decision && !retracted.contains(&f.event_id);
    let mut reviews: BTreeMap<&str, &Fact> = BTreeMap::new();
    for fact in facts.iter().filter(live) {
        if let (Some(target), Some(_)) = (fact.ref_id.as_deref(), review_state(fact)) {
            let newer = reviews.get(target).is_none_or(|seen| fact.seq >= seen.seq);
            if newer {
                reviews.insert(target, fact);
            }
        }
    }
    let mut rows: Vec<AgentDecision> = facts
        .iter()
        .filter(live)
        .filter(|f| f.status.as_deref() == Some(AGENT_DECIDED))
        .map(|decision| {
            let review = reviews.get(decision.event_id.as_str()).copied();
            AgentDecision {
                review_state: review.and_then(review_state).unwrap_or("unreviewed"),
                decision: decision.clone(),
                review: review.cloned(),
            }
        })
        .filter(|row| !unreviewed_only || row.review.is_none())
        .collect();
    rows.sort_by_key(|row| row.decision.seq);
    rows
}

/// One line per decision for text mode.
pub(crate) fn text(rows: &[AgentDecision]) -> String {
    let pending = rows.iter().filter(|r| r.review.is_none()).count();
    let mut out = format!("agent-made decisions {} (unreviewed {pending})", rows.len());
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

    fn decision(id: &str, seq: i64, status: Option<&str>, ref_id: Option<&str>) -> Fact {
        Fact {
            event_id: id.to_string(),
            seq,
            kind: FactKind::Decision,
            tool: Some("codex:01".to_string()),
            subject: format!("subject {id}"),
            status: status.map(str::to_string),
            ref_id: ref_id.map(str::to_string),
            ..Fact::default()
        }
    }

    #[test]
    fn lists_only_agent_made_decisions_with_their_latest_review() {
        let facts = vec![
            decision("a", 1, Some(AGENT_DECIDED), None),
            decision("b", 2, Some("binding"), None),
            decision("c", 3, Some(AGENT_DECIDED), None),
            decision("r1", 4, Some("user-overturned"), Some("a")),
            decision("r2", 5, Some("user-confirmed"), Some("a")),
            // A reply that is not a review leaves the decision unreviewed.
            decision("n", 6, Some("binding"), Some("c")),
            decision("d", 7, None, None),
        ];
        let all = agent_decisions(&facts, false);
        let got: Vec<_> = all
            .iter()
            .map(|r| (r.decision.event_id.as_str(), r.review_state))
            .collect();
        assert_eq!(got, [("a", "confirmed"), ("c", "unreviewed")]);
        assert_eq!(all[0].review.as_ref().unwrap().event_id, "r2");
        let queue = agent_decisions(&facts, true);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].decision.event_id, "c");
        assert!(text(&all).starts_with("agent-made decisions 2 (unreviewed 1)"));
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
            decision("a", 1, Some(AGENT_DECIDED), None),
            decision("b", 2, Some(AGENT_DECIDED), None),
            decision("r", 3, Some("user-confirmed"), Some("b")),
            retract("x1", 4, "a"),
            retract("x2", 5, "r"),
        ];
        let rows = agent_decisions(&facts, false);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].decision.event_id, "b");
        assert_eq!(rows[0].review_state, "unreviewed");
    }
}
