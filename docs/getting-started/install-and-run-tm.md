# Install and Run trusty-mpm (tm) on Your Laptop

## Prerequisites

✓ **Claude Code** — You need Claude Code installed. If not, install it from https://claude.com/download.

✓ **git and tmux** — Standard Unix tools. `tctl install` checks for them and prints an install hint for each one it cannot find.

✓ **curl** — The installer is fetched with `curl`, which it also needs to run.

✓ **python3 3.9 or newer** — The Architect's setup runs it. The installer refuses to install anything without it (`--no-service` skips that setup and the check). macOS: `brew install python3`.

On Ubuntu, run `sudo apt-get update && sudo apt-get install -y curl ca-certificates git python3 tmux` (as root, leave out `sudo`), and install Claude Code separately.

✓ **rtk** (optional) — `tm compress` shells out to it; without it `tm` falls back to a slower native compressor. macOS: `brew install rtk`. Linux: the installer prints no remedy; see https://github.com/rtk-ai/rtk. Do not run `rtk init`.

✓ **cargo** (fallback only) — The installer downloads prebuilt binaries. It runs `cargo install` only when it cannot get one.

✓ **Network access** — The install downloads prebuilt binaries and the content bundle from GitHub, and falls back to `cargo install` (crates.io). When a build is already installed and the crates.io version lookup fails, the installer refuses to replace it and changes nothing. For the offline content route, see [Content step](#content-step-tm-content-update).

**Supported platforms:**
- macOS (Apple Silicon: M1, M2, M3, …)
- Linux (x86_64, arm64)

---

## Quickstart: the three-step path

You do not configure any crate by hand.

1. **Run the installer.** It installs `trusty-mpm` (`tm`), the services it
   needs and the Architect's files. It does not start a session.

   Before you run the installer, install Claude Code, git, curl, tmux and python3 3.9 or newer. On Ubuntu, run `sudo apt-get update && sudo apt-get install -y curl ca-certificates git python3 tmux` (as root, leave out `sudo`), and install Claude Code separately.

   ```bash
   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
   ```

   Then open a new terminal, or run `export PATH="$HOME/.cargo/bin:$PATH"`.

   On Linux, the installer does not start the memory and search services. Start them with `trusty-memory start` and `trusty-search start`. On Linux, `trusty-search start` may print Terminated and exit with status 143; the service still starts, and `trusty-search health` confirms it.

2. **Run `tm architect`.** The installer prints this as its next step. It
   starts the Architect and attaches to it:

   ```bash
   tm architect
   ```

3. **Ask the Architect to configure the rest.** It knows which crate does
   what, and it changes settings for you on request.

The installer does all deterministic installation. The Architect does the
configuration and optimization that need judgment.

---

## Manual route: `tctl install`

Use this route to install or repair members yourself, without the Architect.

```bash
# 1. Install trusty-mpm and its dependencies (memory + search daemons)
tctl install trusty-mpm

# 2. Verify installation
tctl status

# 3. Run tm in any git repo
cd ~/your-project
tm
```

If `tctl` is not on your `PATH`, add `~/.cargo/bin` to it first (the
installer offers to do this).

**Done.** You now have trusty-mpm running and can start Claude Code sessions with `tm`.

---

## What You Just Installed

When the installer ran `tctl install` (or you ran `tctl install trusty-mpm`), these members were installed —
to `~/.cargo/bin` (or `$CARGO_HOME/bin` if set), whether the installer used a
prebuilt binary or fell back to `cargo install` for your platform:

- **`trusty-mpm`** (binaries: `trusty-mpm` and `tm`) — the session orchestrator. Manages Claude Code sessions, coordinates with daemons, provides the CLI and daemon interface.
- **`trusty-memory`** — long-term memory storage daemon. Stores development context, notes, snippets. Runs as a launchd service on macOS. Linux has no unit for it; run `trusty-memory start`.
- **`trusty-search`** — hybrid code search daemon (BM25 + vector + knowledge graph). Indexes your projects. Runs as a launchd service on macOS; on Linux, install the system unit `deploy/systemd/trusty-search.service`.

These three form the core of the trusty-mpm platform. The installer also sets up `tctl` (a transitional alias to `trusty-installer`, the control plane binary) which orchestrates installation, upgrades, and system health checks.

---

## Detailed Installation Guide

These steps detail what the installer does and the manual route.

### Step 1: Download and Install the Installer

The one-liner (`curl | sh`) downloads a prebuilt `trusty-installer` binary, verifies its SHA-256 checksum, and installs it to `~/.cargo/bin`:

```bash
curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
```

**What happens:**
1. Detects your platform (macOS arm64, Linux x86_64/arm64).
2. Downloads the latest prebuilt `trusty-installer` release.
3. Verifies the binary's SHA-256 checksum against the published value.
4. Installs `trusty-installer` and creates a `tctl` alias to `~/.cargo/bin`.
5. Adds `~/.cargo/bin` to your `$PATH` if a new shell would not find it (with bash at a terminal, it asks first).
6. Runs `tctl install` (interactive) to begin the full stack install.

**Non-interactive mode** (for CI/scripts):
```bash
curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh -s -- -y
```

**Pin a specific version:**
```bash
curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | TRUSTY_VERSION=x.y.z sh
```

**Environment variables:**
| Variable | Effect |
|---|---|
| `TRUSTY_VERSION` | Pin a release version; default: latest |
| `TRUSTY_INSTALL_DIR` | Install directory; default: `~/.cargo/bin` (`$CARGO_HOME/bin` if set) |
| `TRUSTY_YES=1` | Skip all prompts (same as `-y` flag) |
| `TRUSTY_FORCE=1` | Re-download even if already installed |
| `TRUSTY_NO_MODIFY_PATH=1` | Don't modify shell PATH |

### Step 2: Install trusty-mpm and Dependencies

Once `tctl` is installed, install the full stack:

```bash
tctl install trusty-mpm
```

This command:
- Automatically installs trusty-mpm **and its transitive dependencies** (trusty-memory, trusty-search) in the correct order.
- Prefers prebuilt binaries (fast download + verify). Falls back to `cargo install` if prebuilts are unavailable.
- Health-gates each installation (verifies the binary exists and responds to `--version`).
- Starts daemons as launchd services on macOS. On Linux it places no service units; start memory and search with `trusty-memory start` and `trusty-search start`.
- Runs `tm content update` once `trusty-mpm` is placed; see [Content step](#content-step-tm-content-update).

**Flags** (`tctl install --help` is authoritative):

| Flag | Effect |
|---|---|
| `--dry-run` | Preview the members, binaries and planned service actions; installs nothing. |
| `--no-service` | Install binaries only, with no service bootstrap. Also settable with `TCTL_NO_SERVICE_BOOTSTRAP`. |
| `--no-verify` | Skip the post-install `ensure` and `stack health` pass. |
| `--force` | Let the `trusty-mpm` supervisor bootstrap replace an older-or-equal registered launchd supervisor. |

To check one member against the DOC-1 contract afterwards, run `tctl doctor --self-check <member>`.

#### Content step: `tm content update`

A fresh install runs `tm content update`, which fetches the content release from GitHub. Until it has run, the content checks in `tm doctor` fail. A failure of the step exits non-zero and names `tm content update` as the remedy; the binaries stay in place.

Offline, download the content release where you have access, then install it by hand. The release's `.sha256` sidecar must sit beside the bundle, so download both assets into `<dir>`:

```bash
gh release download <content-vX.Y.Z tag> --repo bobmatnyc/trusty-tools
tm content install --from <dir>/<content-vX.Y.Z tag>.tar.gz
```

`TRUSTY_CONTENT_OFFLINE=1` turns off the first-use fetch that `tm` runs itself.

**If you want all installed members (including trusty-analyze, trusty-console):**
```bash
tctl install
```

Or install a specific member:
```bash
tctl install trusty-search
```

### Optional: Connect Chrome with trusty-browser (macOS)

`trusty-browser` lets agents work in a Chrome profile that you connect. Run this
in a terminal:

```bash
tctl install trusty-browser
```

It installs the browser, starts its background service, and opens
`trusty-browser setup`. That tells you what to click in Chrome, waits for
**Connect**, asks once whether agents may use the browser (the default is no),
and checks the connection. If you stop it, run `trusty-browser setup` to
continue.

A plain `tctl install`, or one without a terminal, asks nothing about Chrome. It
ends with the command above.

**Older versions:** if `tctl install --help` does not name `trusty-browser setup`,
your `tctl` installs the browser but does not open the setup. Run
`trusty-browser setup` yourself. If `trusty-browser setup --help` fails, your
`trusty-browser` has no guided setup. Connect it by hand:

1. Run `trusty-browser install-service --no-sign`.
2. Run `trusty-browser extension-path`. It prints a folder.
3. In a Chrome profile that is signed in to a Google account, open
   `chrome://extensions`, turn on **Developer mode**, click **Load unpacked** and
   select that folder.
4. Click the puzzle icon, **Trusty Browser**, **Connect**, then **Allow**.

After a later upgrade, `tctl upgrade` restarts the browser service at once.
Attached agents must connect again; your Chrome connections stay.

### Step 3: Verify Installation

Check the status of all daemons:

```bash
tctl status
```

**Example output (trimmed; `tctl status` is authoritative):** the real output has one row per stable-set member, in this order: `trusty-search`, `trusty-memory`, `trusty-analyze`, `trusty-review`, `tga`, `trusty-events`, `trusty-console`, `trusty-architect`, `trusty-summarizer`, `trusty-browser`, `trusty-mpm`, `trusty-installer` (12 rows). The health values and the verdict depend on your host.
```
tctl status — stack summary
  trusty-search      <version>    up
  trusty-memory      <version>    up
  trusty-analyze     <version>    down
  ...
  trusty-mpm         <version>    up
  trusty-installer   <version>    <health>
verdict: healthy (exit 0)
```

Each row shows the installed version of that member, or `(absent)`. `tctl version` prints the same versions.

The core members (`trusty-search`, `trusty-memory`, `trusty-mpm`) should be **up**. The other daemons are optional.

Run a deeper diagnostic:

```bash
tm doctor
```

This performs a full health check:
- Confirms all agents and skills are deployed.
- Verifies daemons are reachable (trusty-memory, trusty-search).
- Checks for orphaned session worktrees.
- Reports any misconfigurations.

**Example output (excerpt; the real report lists about 100 rows, and the paths are your own):**
```
trusty-mpm doctor
  ✅ agents                45 agent file(s) deployed in ~/.trusty-tools/trusty-mpm/claude-config/agents with manifest; 45 delegatable
  ✅ skills                312 skill(s) in ~/.claude/skills
  ✅ skill_source          64 skill file(s) available in ~/.trusty-mpm/framework/skills
  ✅ memory                trusty-memory healthy at ~/Library/Application Support/trusty-memory/trusty-memory.sock, workers progressing
  ✅ events                trusty-events serving at ~/Library/Application Support/trusty-events/trusty-events.sock: the bus answered a subscription within 2s.
  ✅ gh_account            active gh account: `bobmatnyc`
  ✅ trusty_mpm_daemon     trusty-mpm daemon: reachable (via unix socket ~/Library/Application Support/trusty-mpm/trusty-mpm.sock)
  ✅ daemon_version        running daemon (v1.15.0, build 1796093980325113000) matches the installed binary
```

Each row starts with ✅ (pass), ⚠️ (warning), ❌ (failure) or ❔ (timed out, state unknown). The last line is the verdict, for example `overall: ❌ one or more checks failed`. A warning or failure row names the fix, often a `tm doctor --fix` or `tm repair` command.

### Step 4: First Run — Try tm

Navigate to any git repository and run:

```bash
cd ~/your-git-project
tm
```

On first run, you'll see the guided setup:
- Asks if you want to use Claude Code (you do).
- Configures the session name (defaults to the repo name).
- Launches a Claude Code session in a tmux window with trusty-mpm's framework loaded.

Let `tm` create the project clone for you: `tm run <owner>/<repo>` clones to `~/trusty-mpm-projects/<owner>/<repo>`. It is the one command that both clones and registers the project, and it refuses before cloning when the daemon is not running. Do not hand-clone into a flat directory. See [Let `tm` Create Your Project Clones](canonical-clones.md).

Inside the session, you have access to all trusty-mpm tools: `tm sessions`, `tm load`, `tm doctor`, memory recall, code search, and the full agent/skill ecosystem.

---

## Updating trusty-mpm

### Check for Updates

```bash
tctl updates
```

Shows available updates for all installed members, with changelog headlines.

### Upgrade

```bash
tctl upgrade
```

Upgrades all members to the BOM-pinned stable versions, then restarts daemons. Idempotent — safe to run multiple times.

**Upgrade a single member:**
```bash
tctl upgrade trusty-search
```

---

## Troubleshooting & Common Tasks

### Q: Do trusty-mpm and trusty-memory need macOS Full Disk Access?

**A: No.** Full Disk Access is required only for `trusty-search`, which may index external volumes (`/Volumes/…`).

`trusty-mpm` manages sessions and git worktrees under `$HOME` only — no TCC-protected paths. `trusty-memory` reads from `$HOME` only. Neither requires FDA re-granting.

If you see a warning about FDA, it applies to `trusty-search` only. Run `tm doctor` to see details.

### Q: How do I restart the daemons?

Use the graceful restart convention (SIGTERM, not SIGKILL):

```bash
# On macOS — each daemon's own `service install` is the restart. It writes the
# unit, evicts any agent an older installer registered under a different label,
# reloads only when something actually changed, and puts the previous unit back
# if the new one fails to load.
trusty-search service install
trusty-memory service install
```

trusty-mpm's daemon is supervised rather than self-installing, so unload it, wait
for it to exit, then load it:

```bash
launchctl bootout gui/$(id -u)/com.trusty.mpm;
for i in $(seq 30); do launchctl print gui/$(id -u)/com.trusty.mpm >/dev/null 2>&1 || break; sleep 1; done;
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.trusty.mpm.plist
```

Do not use `kickstart -k` for `com.trusty.mpm`: it keeps the old service
settings and skips the session drain. Before you restart it, follow
[Restart the daemon and dependent services](../reference/install-checkpoint.md#5-restart-the-daemon-and-dependent-services).

For `trusty-search` and `trusty-memory`, do not replace `service install` with a
hand-run `launchctl bootout` / `bootstrap` pair. The legacy file
`com.trusty.trusty-search.plist` does not exist, because `service install`
deletes it as a legacy alias of `com.trusty.search`. A hand-run pair also cannot
evict a unit registered under a different label, and leaves the daemon down if
the bootstrap fails.

On Linux, the repository ships service units, including these two. Neither is installed for you: copy them in place yourself.

```bash
# trusty-search: a system unit (deploy/systemd/trusty-search.service)
sudo systemctl restart trusty-search

# trusty-mpm supervisor: a user unit (crates/trusty-mpm/deploy/supervisor/trusty-mpm-supervisor.service)
systemctl --user restart trusty-mpm-supervisor
```

There is no `trusty-memory` unit. Restart it with `trusty-memory restart`.

### Q: How do I uninstall?

**On macOS, stop the daemons first, while their binaries still exist to do
it.** Unloading before deleting matters both ways: a daemon left running after
its binary is gone gets no cleaner, and a plist deleted while its job is still
registered leaves launchd running a copy you can no longer address by file.

```bash
trusty-search service uninstall 2>/dev/null || true
launchctl bootout gui/$(id -u)/com.trusty.memory 2>/dev/null || true
launchctl bootout gui/$(id -u)/com.trusty.mpm 2>/dev/null || true
rm -f ~/Library/LaunchAgents/com.trusty.*.plist
```

**Then remove the binaries.** Both the prebuilt path (`tctl install` or the
one-liner) and the `cargo install` or build-from-source path use `~/.cargo/bin`
(or `$CARGO_HOME/bin` if you've overridden `CARGO_HOME`); the one-liner's
location is also overridable via `TRUSTY_INSTALL_DIR`. Use `rm -f` so a name
that is already missing doesn't stop the command:

```bash
rm -f ~/.cargo/bin/{trusty-mpm,tm,trusty-memory,trusty-search,trusty-installer,tctl}
```

(`trusty-mpm` installs two binaries, `trusty-mpm` and `tm` — both need
removing. Installed an optional member too, e.g. `trusty-analyze` or
`trusty-console`? Add its name to both brace lists.)

**If you installed via mise** (`mise use -g cargo:trusty-mpm`, or mise's
automatic reshimming of `~/.cargo/bin` after a plain `cargo install`), the
command on your `$PATH` may be a shim in `~/.local/share/mise/shims/`, not the
binary itself — check with `which -a tm` (or any of the other names above). The
`rm -f` above does not touch that shim file, so run `mise reshim` afterward to
prune it:

```bash
mise reshim
```

Skip that step and the shim lingers on disk; invoking it fails loudly rather
than silently, e.g.:

```
mise ERROR trusty-mpm is not a valid shim. This likely means you uninstalled a
tool and the shim does not point to anything. Run `mise use <TOOL>` to
reinstall the tool.
```

Confirm everything is gone:

```bash
command -v trusty-mpm tm trusty-memory trusty-search trusty-installer tctl
```

Every name should print nothing.

### Q: Installation failed. What do I do?

1. **Check for missing tools:**
   ```bash
   which claude git curl tmux python3 rtk
   ```
   If any are missing, `tctl install` prints an install hint for the ones it checks. Install them, then re-run.

2. **Check network:** The installer downloads prebuilt binaries and the content bundle from GitHub, and consults crates.io before a `cargo install` fallback replaces an installed build. A failed lookup makes it refuse and change nothing. Verify you can reach `github.com`:
   ```bash
   curl -I https://github.com/
   ```

3. **Check logs:** The installer writes logs to stderr. Save them and review:
   ```bash
   tctl install trusty-mpm 2>&1 | tee install.log
   ```

4. **Fall back to cargo install:** If prebuilts fail, the installer falls back to `cargo install`. Ensure Rust 1.94+ is installed:
   ```bash
   rustc --version
   cargo --version
   ```

5. **Run with verbose output:**
   ```bash
   tctl install trusty-mpm -v -v
   ```

### Q: How do I use trusty-mpm with an existing Claude Code project?

If you already have a Claude Code project that was NOT created with trusty-mpm, you can migrate it:

1. In your project directory, run:
   ```bash
   tm load
   ```

2. This provisions a trusty-mpm-managed workspace, sets up the configuration, and launches a new session.

3. All future sessions in that project will run under trusty-mpm's framework.

### Q: What is the difference between trusty-mpm and claude-mpm?

See [claude-mpm vs trusty-mpm — Differences & Install](./claude-mpm-vs-trusty-mpm.md) for a detailed comparison.

---

## Reference

### tctl Commands Cheat Sheet

| Command | What it does |
|---|---|
| `tctl install [members]` | Install trusty-mpm and dependencies (or named members). Default: all enabled. |
| `tctl upgrade [members]` | Upgrade to BOM-pinned versions. |
| `tctl updates` | List available updates + changelog. |
| `tctl status` | One-line stack summary. |
| `tctl stack doctor [member]` | Deep diagnostic sweep — tools×scope matrix, drill-down, remediation. |
| `tctl doctor --self-check <member>` | Per-member DOC-1 conformance self-check (contract envelope, `verbs[]`, secret redaction). |
| `tctl config` | Print effective configuration. |
| `tctl version` | Print versions: installer + stack members. |
| `tctl start [members]` | Start daemon(s). |
| `tctl stop [members]` | Stop daemon(s). |
| `tctl restart [members]` | Gracefully restart daemon(s). |

### tm Commands Cheat Sheet

| Command | What it does |
|---|---|
| `tm` | Guided setup + launch a Claude Code session in a tmux window. |
| `tm doctor` | Full health check (agents, skills, daemons, worktrees). |
| `tm ls` | List all active sessions. |
| `tm worktrees [--json] [--no-size]` | Count and size of the worktrees the machine-wide ledger (`~/.trusty-mpm/worktrees.jsonl`) records, per project. |
| `tm secrets <verb>` | Project secrets through the trusty-secrets socket: `set`, `list`, `remove`, `import`, `copy`, `assign`, `doctor`. No verb prints a value. |
| `tm memory forget <drawer-id>` | Delete one trusty-memory drawer. `--fact-key <key>` names the drawer by its slot instead of its id. |
| `tm services list` | Manifest-driven daemon status. trusty-search is probed over its Unix socket. |
| `tm run <owner>/<repo>` | Clone or refresh the project, then start its session in a tmux pane. |
| `tm load <alias>` | Clone or refresh the managed workspace for a registered alias. |
| `tm --version` | Print trusty-mpm version. |
| `tm --help` | Show all available commands. |

### Environment Variables

| Variable | Effect |
|---|---|
| `TRUSTY_MEMORY_SOCKET` | Unix socket path of the trusty-memory daemon (e.g., for CI). Default: the socket in the daemon's data directory. |
| `TRUSTY_SEARCH_SOCKET` | Unix socket `tm`, `tctl` and the `trusty-search` CLI dial to reach the daemon. Default: the socket in the daemon's data directory. |
| `RUST_LOG` | Set tracing level (e.g., `RUST_LOG=debug` for verbose output). |

---

## Next Steps

- **Run your first session:** `cd ~/your-project && tm`
- **Understand the architecture:** Read [trusty-mpm architecture overview](../../content/instructions/docs/ARCHITECTURE-MEMORY-SESSIONS-SEARCH.md)
- **Learn about sessions & worktrees:** See the architecture doc above.
- **Explore the broader ecosystem:** Read the [root README](../../README.md) for trusty-search, trusty-memory, and trusty-analyze.
