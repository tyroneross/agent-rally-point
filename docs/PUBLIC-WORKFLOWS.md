<!-- SPDX-License-Identifier: Apache-2.0 -->
# Public Rally workflows

All commands below belong to the open-source build. A private engine, paid provider or another RossLabs application must never be required for the manual room workflow. Host-specific features require their documented host. The inventory covers top-level commands, with representative checks for each family. It does not certify every option or provide a cryptographic audit.

For one feature across several tools, use the [assignment lifecycle](ASSIGNMENT-LIFECYCLE.md). The [implementation assessment](PRODUCT-STATUS.md) separates the public workflow from optional transport and future automation.

## CLI inventory v1

| Workflow | Commands | Implementation | Representative check | Expected result |
|---|---|---|---|---|
| First run | init doctor version | crates/rally-cli/src/init.rs | scripts/rally-first-run.py | Preview is inert, setup is reversible and an edit survives undo. |
| Identity and participation | whoami enter ack hooks hook | crates/rally-cli/src/hooks_config.rs | crates/rally-cli/tests/init_consumer_repo.rs | Settings explain their source. Explicit user off wins. |
| Work ownership | check claims claims-refresh owners self-exit-check | crates/rally-cli/src/claim_authority.rs | crates/rally-cli/tests/claim_lifecycle_authority.rs | An active exclusive claim prevents a conflicting strict write. |
| Messaging | say inbox replies retract | crates/rally-cli/src/lib.rs | crates/rally-cli/tests/inbox_multi_tool.rs | Reading a handoff does not acknowledge it. |
| Project directory | projects | crates/rally-cli/src/projects.rs | crates/rally-cli/tests/project_inbox.rs | Selecting a project grants no edit rights. |
| Same-machine stream | local-stream | crates/rally-cli/src/local_stream.rs | crates/rally-cli/tests/local_stream.rs | Direct messages replay in order. Conflicting retries fail and replies stay tied to the original message. |
| Automatic handoffs | delivery | crates/rally-cli/src/delivery_local.rs | tests/scripts/test_delivery_local.sh | The worker delivers addressed work to an eligible managed session. |
| Coordination | room next status watch recent lead mission board backlog decisions artifacts risks dag wake-due | crates/rally-cli/src/lib.rs | crates/rally-cli/tests/cli_guardrails.rs | Local room state and projections remain accessible. |
| History and diagnostics | retrospective rotate migrate-legacy check-ci | crates/rally-cli/src/store.rs | crates/rally-cli/src/lib.rs | Preserve the ledger and distinguish errors from empty results. |
| Setup and routing | setup routes route-findings | crates/rally-cli/src/runtime_setup.rs | crates/rally-cli/tests/runtime_setup.rs | A discovery probe does not grant permission to install. |
| Agent execution | run task-worker sessions session adopt attach capture stop locate inject | crates/rally-cli/src/lib.rs | crates/rally-cli/tests/session_resource_admission.rs | A managed session requires its host and resource checks. |
| Worktrees | worktree | crates/rally-cli/src/worktree_plan.rs | crates/rally-cli/tests/worktree_plan.rs | Plan scoped changes in the selected checkout. |
| Local daemon | daemon | crates/rally-cli/src/daemon_client.rs | crates/rally-cli/tests/daemon_start_process_group.rs | The public daemon can start independently. |

## Other public surfaces

- [Release installation](../scripts/install-rally.sh) and [upgrade procedure](UPGRADING.md) use public artifacts. Validate the installer separately from a source build.
- [Public protocol](../crates/rally-protocol), [routing](../crates/rally-router-core), [UI](../crates/rally-ui), [cockpit](../crates/cockpitd) and [daemon](../crates/rallyd) build in the workspace. Run locked workspace tests and the generated host checks.
- [Host integrations](HOST-PLUGIN-SURFACES.md) remain optional. Run the shell hook suite from a clean checkout with isolated HOME. A checkout with hooks deliberately disabled must stay disabled.
- [Self-hosted relay and Docker verifier](../deploy/rally-relay/README.md) have their own acceptance suite. Its bearer credentials are separate from device enrollment. Use public test inputs. A relay check does not establish post-quantum protection or autonomous provisioning.

## Reproduce

Run from a clean checkout of the revision under review with the pinned Rust toolchain, Git and Python 3.9 or later. Fetch locked dependencies once before offline checks. Record the checkout SHA and the version of the tested binary.

```sh
git rev-parse HEAD
python3 tests/scripts/test_check_command_conformance.py RealRepoTest
cargo fetch --locked
cargo build --locked --offline -p rally-cli
python3 scripts/check-public-workflows.py --bin target/debug/rally
cargo test --workspace --locked --offline
python3 scripts/generate_host_surfaces.py --check
```

The workflow check fails for a newly advertised command missing from the table, a missing referenced file, an external Cargo path dependency or an unsuccessful disposable exercise. Remote dependencies still need a clean public fetch. To qualify an official release, repeat against the published archive on clean macOS and Linux hosts and verify offline use after installation.
