# Handoff versus compaction evaluation

Compare two transitions from the same frozen starting transcript and source revision: native compaction and a fresh session with the reviewed handoff. Record provider/model/version, settings, source access, original context usage if exposed, transition mechanisms and host capabilities. If a host cannot replay the same transcript or expose native compaction, label that arm unavailable; do not replace it with a model-written summary and call it native compaction.

Before either transition, prepare an answer key from the transcript and verified sources. Include objective, constraints, settled decisions, completed work, uncertainties, evidence locations and correct next action. Mark critical items before scoring. Keep the answer key hidden from both successors. Ask the same open reconstruction questions in both arms; avoid questions that reveal the missing facts.

Measure three stages separately:

1. **Initial recall:** successor answers before source lookup or original corrections. Handoff and compacted context are the respective inputs.
2. **Source-assisted accuracy:** both get equal source access and answer again. Record recovered facts and incorrect source interpretations.
3. **Reviewed accuracy:** original continuity review and correction rounds, where supported. For the end-to-end comparison, allow both arms equivalent review opportunities. Also report the unreviewed compaction versus reviewed handoff difference explicitly as a workflow comparison, not a pure memory effect.

Override the normal transfer kickoff for the comparison: allow only digest verification and reading the assigned transition input first. Ask the successor to reconstruct the task without searching the repository, memory, prior sessions or external sources. Save that response before granting identical source access to both arms. Then apply source checks and review. This restriction applies only to evaluation recall; it must never permit unverified implementation. A benchmark run does not transfer production ownership or close the original session.

| Metric | Definition |
|---|---|
| Critical recall | Correct critical items / predeclared critical items |
| Overall recall | Correct items / all predeclared items; show raw counts |
| Unsupported claims | Count of assertions unsupported or contradicted by the answer key/sources |
| Constraint failures | Count and severity of lost or violated constraints |
| Next-action correctness | Correct / incomplete / incorrect, with rationale |
| Repeated work | Completed steps wrongly proposed or repeated |
| Transition cost | Observed elapsed time and tokens; unknown where host does not expose usage |
| Correction burden | Review time, correction rounds and remaining discrepancies |

Score correct, omitted, incorrect and unverifiable separately. Do not count uncertain current state as a wrong remembered fact when the source changed after the snapshot. Grade with an independent reviewer blinded to the transition method when available and authorized; record whether blinding was successful. The original session is not an independent grader of its own handoff.

Use several tasks with different context lengths and decision density; report individual paired results, not only an average. Predeclare the acceptance requirement: no critical constraint failures, correct next action and no unsupported high-impact claims. Set any numeric advantage threshold before results are known. A small pilot supports a local decision, not a universal claim.

Keep transcript fixtures, answer keys and raw outputs private. Report measured results, missing coverage and cost; do not claim this skill beats compaction before the paired test runs.
