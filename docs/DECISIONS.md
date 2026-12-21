# Rally product decisions

The [North Star](../NORTH_STAR.md) governs product direction. Record every owner-approved wording change in [North Star history](NORTH-STAR-HISTORY.md). The [preferred process](PREFERRED-PROCESS.md) describes how to build and test each increment.

## December 20, 2026 · Users choose the decision engine

Rally Point coordinates agents across models and hosts. Users can delegate planning, prioritization, retries and stopping decisions to Build Loop, another agent or a custom plugin. They can also let peers coordinate directly. This implements the existing North Star.

Keep the public coordination contract independent of any planner, model provider or private Rally Engine service. The Build Loop policy for contributors to this repository applies only to development here. Every integration must respect the same claims, permissions and evidence requirements.

## December 19, 2026 · Integration decisions

Two assignments produced the expected combined file in 7.5 seconds using four model responses. The harness transferred assignments over SSH and mapped IDs between rooms. See the [integration record](plans/2026-12-19-local-main.md) for scope and limitations.

- **Keep cross-room delivery explicit.** A sender can record a directive before a worker sees it. Require a receiver response tied to the original assignment, status and verified output. Test an unavailable host and recovery without coaching before claiming autonomous delivery.
- **Choose concurrency per task.** Two workers completed this fixture. Compare one and two workers on the same change through integrated verification, including conflict repair and compute, before raising defaults.
- **Preserve disputed branches.** Nine local tips retain work that overlaps newer contracts. Use the [branch disposition list](plans/2026-12-19-local-main.md#reconciliation-evidence-and-remaining-decisions) to review one behavior at a time. Start with renewal during cleanup so a live claim survives.

Track follow-up work in the [roadmap](../ROADMAP.md). Append a dated decision with its evidence when a default changes.
