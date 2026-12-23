## One harness per project

trusty-code (binary `tcode`) is a coding harness bound to one project. One
`tcode serve` process serves one project root. It takes task requests from the
command line, from its terminal UI, and from MCP callers, and runs each task
through a session the daemon owns.

The daemon listens on a Unix socket in your data directory, created `0600`
inside a `0700` directory, or serves NDJSON on stdio with `--stdio`. It opens
no TCP listener.

## Install

trusty-code is published on crates.io. Install it with cargo, which needs Rust
1.94 or later:

```bash
cargo install trusty-code --locked
```

Check the install with `tcode --version`. The output carries the version and
its build provenance. Prebuilt archives are attached to each
`trusty-code-v<version>` GitHub release.

## Your Claude Code configuration, read in place

`tcode` looks up agents, skills, plugins, `settings.json` and `CLAUDE.md` in
three directories, highest precedence first:

1. `<project>/.trusty-code/`, its own directory, which it reads and writes.
2. `<project>/.claude/`, read only.
3. `<project>/.open-mpm/`, a legacy input, read only.

Writes go to `.trusty-code/` only. A write aimed outside it, including one that
reaches outside through a symlink, is refused. A directory that exists but
cannot be read is skipped with a warning naming the path. `tcode paths show`
reports which directory won for each entry, and `tcode paths import` copies an
existing `.claude/` catalog into `.trusty-code/`.

## Commands

- `tcode serve [--project <PATH>] [--stdio]` starts the daemon.
- `tcode tui [--project <PATH>]` opens the terminal UI and attaches to the
  daemon, starting it if needed.
- `tcode run-task <agent> <task>` runs a task through a daemon-owned session.
- `tcode session`, `attach`, `cancel` and `transcript` list, inspect and
  operate on sessions.
- `tcode workstream` manages workstreams.

`run-workflow` is reserved and not implemented.

## Choosing the model per run

`run-task` takes three overrides, each with an environment fallback:

- `--pm-model <SLUG>` (`TCODE_PM_MODEL`) pins the top-level agent's model.
- `--engineer-model <SLUG>` (`TCODE_ENGINEER_MODEL`) pins the delegated
  engineer's model.
- `--max-turns <N>` (`TCODE_MAX_TURNS`) sets the top-level loop's turn cap.
  The built-in cap is 8, and `0` is rejected.

The default model is an OpenRouter slug served under zero data retention. If a
model call fails because of the chosen model, `tcode` names the model and the
two remedies instead of returning a bare HTTP status.

## Credentials

Provider API keys are stored in `~/.trusty-tools/credentials.toml`, a `0600`
file shared with the other trusty-* binaries. `tcode config keys test
<provider>` checks a stored key.
