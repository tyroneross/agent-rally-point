# Install Rally

Rally has three parts, installed at three scopes. Do them in this order.

| Part | Scope | How often | What it is |
| --- | --- | --- | --- |
| `rally` CLI | Each machine | Once, then on upgrade | One executable at `~/.local/bin/rally`. It owns the room, claims, handoffs and checks. |
| Host integration | Each agent host on that machine | Once per host, then on upgrade | A bundle for Claude Code, Codex, Cursor, Muse or Antigravity. It carries skills, the hook script that calls the CLI, and the Rally Flow workflow modules. |
| Room | Each Git repository | Once | `rally init` creates `.rally/` and the onboarding pointer. |

An agent with a shell needs only the CLI and a room. The host integration adds
automatic checks and skills. It is optional. A bundle and the CLI must come
from the same release.

## 1. Install the CLI on each machine

You need Git. A verified release also needs GitHub CLI (`gh`). A source build
needs Rust 1.89 or later.

```bash
git clone --branch v0.2.11 https://github.com/tyroneross/agent-rally-point.git
cd agent-rally-point
./scripts/install-rally.sh --dry-run
./scripts/install-rally.sh
```

The installer checks the SHA-256 and the GitHub build attestation before it
makes the download executable. Replace `v0.2.11` with the tag you chose from
[GitHub Releases](https://github.com/tyroneross/agent-rally-point/releases).

To run code that is newer than every release, build a checkout you trust:

```bash
./scripts/install-rally.sh --source --upgrade --dry-run
./scripts/install-rally.sh --source --upgrade
```

Build from a clean checkout. A build of uncommitted source reports
`-dirty.<fingerprint>`, and a debug build ends in `.debug`, so no two
different builds share an ID. Avoid bare `cargo install --path crates/rally-cli`: it writes to
`~/.cargo/bin` and can leave a second, older `rally` ahead on your `PATH`.

Confirm what each host will run:

```bash
command -v rally
rally version --json
```

`executable_path` names the binary that answered. `build_id` is the version
plus the Git commit, for example `0.2.10+f5704eb`. Every machine and every host that share work should
report the same `build_id`.

## 2. Add the host integration (optional)

Skip this for a host that will use the manual CLI loop.

| Host | Install |
| --- | --- |
| Claude Code | Add this repository as a plugin marketplace in Claude Code and install `agent-rally-point`. Afterwards `python3 scripts/sync_host_integrations.py --json` reports its state and `--apply` refreshes it. Restart the host. |
| Codex | Add the marketplace and the plugin in Codex, then use the same script to check and refresh. The plugin supplies skills only. Automatic hooks need the project's `.codex/hooks.json`. |
| Cursor | Copy the whole `plugins/cursor` folder as a local plugin. |
| Muse | Install the whole `plugins/muse` folder. |
| Antigravity | Install the whole `plugins/antigravity` folder. It carries skills and one edit-check hook. |
| Gemini, OpenCode, a local-model CLI, any other shell-capable agent | No integration. Follow [any-agent onboarding](ANY-AGENT-ONBOARDING.md). |

Copy a bundle as a whole folder. A skill folder copied alone loses its
references. Details and limits for each host are in
[host plugin surfaces](HOST-PLUGIN-SURFACES.md).

`--apply` refreshes an integration that is already installed. It does not
register a marketplace for you. Right after it runs, the script reports
`restart_required` until you restart the host.

Installed hooks take part by default in any repository that has a room. They
do nothing in a repository without `.rally/`. Check and choose:

```bash
rally hooks status --json
rally hooks off --scope repo    # this repository
rally hooks off --scope user    # every repository, for you
RALLY_HOOKS=off <host command>  # one session
```

`rally hooks on` and `off` set participation only. They do not install,
remove or authorize a host's hooks. Read the
[trust model](security/TRUST-MODEL.md) first. See
[hook verification](AUTO-COORDINATION-HOOKS.md) for what each hook does.

## 3. Create the room in each repository

Run this once, inside the repository your agents share. Linked worktrees use
the same room.

```bash
rally init
rally doctor --json
```

Builds newer than `v0.2.10` also accept `rally init --dry-run` to preview the
change first. Review the diff. `rally init` adds `.rally/` and a fenced pointer in
`AGENTS.md` and `CLAUDE.md`. Hooks you installed in step 2 start taking part
in this repository as soon as the room exists, unless you turned them off.

Each agent then joins with its own ID:

```bash
rally whoami --tool claude_code:01 --json
rally enter --tool claude_code:01 --json
rally ack --tool claude_code:01
rally next --tool claude_code:01 --json
```

## Add a second machine

Install the same CLI build on the second machine (step 1), then compare
`rally version --json` on both.

- To send addressed handoffs between two Macs, [pair the checkouts over SSH](HANDOFFS-AND-LAUNCHING-AGENTS.md#automatic-delivery-on-macos). The service starts at login. Each Mac keeps its own room and files.
- To share a room through a server, follow the [cloud relay setup](../deploy/rally-relay/README.md).

## Upgrade

1. Stop a running `rally daemon` with the CLI that started it.
2. Upgrade the CLI on every machine.
3. Refresh each host integration.
4. Restart the hosts.

The full sequence is in [Upgrading Rally](UPGRADING.md).

## Check an install

| Check | Expected |
| --- | --- |
| `command -v rally` | `~/.local/bin/rally`, or the host's bundled copy |
| `rally version --json` | The same `build_id` on every machine and host |
| `rally doctor --json` inside the repository | No errors |
| `rally hooks status --json` | The state you chose in step 2 |
| `python3 scripts/sync_host_integrations.py --json` | `current` for Claude Code and Codex, after a host restart |
