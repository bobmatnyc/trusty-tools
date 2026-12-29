## MPM — Multi-Agent Project Manager

MPM stands for Multi-Agent Project Manager. Trusty MPM is that manager: a
program you install on your own computer and run with the command `tm`. It
manages AI coding sessions in Claude Code, across one project or several.

An agent is an AI worker with one kind of task, such as writing code, testing it
or researching a question. A project-manager session takes what you ask for and
hands the work to agents like these. Trusty MPM starts the sessions, gives each
one its instructions, agents and skills, and keeps track of them until they end.
Its background service writes no code itself: the edits, builds, tests and
research happen in the sessions it starts.

Trusty MPM is not the Python project claude-mpm. The names are similar, but the
two share no code. See [Coming from claude-mpm](#coming-from-claude-mpm).

## Get started

Setup takes two steps. You do not configure anything by hand.

1. **Run the installer.** It installs the binaries and content and sets up the
   harness. It does not start a session.

   Before you run it, install Claude Code, git, curl, tmux and python3 3.9 or newer. On Ubuntu, run `sudo apt-get update && sudo apt-get install -y curl ca-certificates git python3 tmux` (as root, leave out `sudo`), and install Claude Code separately.

   ```bash
   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
   ```

   Then open a new terminal, or run `export PATH="$HOME/.cargo/bin:$PATH"`.

   On Linux, the installer does not start the memory and search services. Start them with `trusty-memory start` and `trusty-search start`. On Linux, `trusty-search start` may print Terminated and exit with status 143; the service still starts, and `trusty-search health` confirms it.

2. **Start the Architect.** The installer prints this as its next step:

   ```
   Next step:
     tm architect
   The Architect configures the rest.
   ```

The Architect configures the rest. The installer does every setup step that
has one right answer; the Architect handles the configuration that needs a
decision.

**Manual route.** The installer runs `tm install`, then `tm fleet init --no-launch`. To set the Architect up yourself, run `tm fleet init`, which also starts its session.

## One binary, one daemon, many sessions

Running one coding session is easy. Running five across three repositories,
remembering which worktree each belongs to and which are still waiting on you,
is the part that goes wrong. trusty-mpm is the process that keeps that straight.

Everything ships as a single binary installed under two names — `tm` and
`trusty-mpm` — with each surface behind a subcommand rather than a separate
package to install and version-match.

- `tm daemon` — the background service everything else talks to.
- `tm tui` — a terminal dashboard across every live session.
- `tm telegram` and `tm slack` — remote control from a phone when you are not at
  the terminal.
- `tm wait` — poll a condition rather than sleep on it: `--for run` until a
  process exits, `--for file` until a sentinel appears (optionally containing a
  string), `--for check` until a pull request's checks settle. It exits 0 when
  the condition holds and 75 while it is still pending, so an agent whose turn
  has a ceiling re-runs the identical command instead of losing the wait.

## Sessions you can walk away from

`tm launch` provisions a session with everything it needs already deployed —
instructions, agent roster, skills — and starts it. `tm ls` and `tm f` find one
again by name or by prefix; `tm attach` reconnects. The daemon holds the roster,
so closing a terminal does not lose the session behind it.

Projects are registered rather than inferred, which is what makes the rest work:
the same directory resolves to the same project every time, across sessions and
across restarts.

## What the harness saved, on the bar and on the commit

The status bar shows what percentage of tokens this session avoided sending,
and the average across every session beside it. The same numbers land on the
commit: a commit made in a tm session carries its tokens in, tokens out,
savings percentage and model id as git trailers, so what a change cost is
readable straight out of `git log` — and by anything that parses trailers.

<!-- include: docs/trusty-mpm/statusline-savings.md -->

## Hooked into the session, not beside it

`tm hook` handles Claude Code lifecycle events — before a tool runs, after it
runs, and when a session stops — and relays them to the daemon. That event feed
is what makes the dashboards live rather than a periodic poll, and it is
readable directly with `tm events`.

An MCP server exposes the same orchestration surface to a session itself, so an
agent can enumerate sessions, delegate work, and read project state through tool
calls rather than by shelling out.

## Worktrees, secrets and memory you can account for

Every worktree the daemon or `tm launch --worktree` creates goes into a
machine-wide ledger at `~/.trusty-mpm/worktrees.jsonl`. `tm worktrees` prints
the count and size per project from it, and `tm doctor` carries the same
numbers in a `worktree_registry` row. A worktree the ledger cannot record is
not created.

`tm secrets` keeps project secrets in trusty-secrets, starting its server on
first use. `set` reads the value from the clipboard or stdin, never an
argument, and no verb prints a value. `list`, `remove`, `import`, `copy` and
`doctor` cover the rest.

`tm memory forget` deletes one trusty-memory drawer by id, or by its slot with
`--fact-key`. `tm memory remember` and `tm memory note` take `--fact-key` and
`--expires-at`, so a new write under a key supersedes the previous fact in that
slot. `--verify <cmd>` stores the command that re-reads the slot's fact.

`tm fleet init` resumes the Architect's earlier Claude conversation when it
relaunches the Architect. `tm fleet init --no-launch` sets the Architect up
without starting its session, which is the form the installer runs.
`tm architect` starts it. `tm pr open` tags a phase pull request with the
`[EPIC_N PHASE_M]` title of its phase issue.

## Coming from claude-mpm

trusty-mpm is not a fork or a version of the Python `claude-mpm` — unrelated
codebases that share an idea. If you already run one, the
[migration guide](/claude-mpm-migration) covers what installs, what carries
over, and what genuinely behaves differently.

## When it goes wrong

`tm doctor` runs a full diagnostic of the stack. On a Rust project it now
reports the shared build environment too — the target directory, the build job
count, and whether sccache is wired in — closing with the line a PM pastes
straight into a dispatched engineer's brief. `tm validate` checks a
workspace's deployed agents, skills, and settings against the canonical roster,
and `tm repair` recovers from a deploy state that has drifted. `tm health`
reports daemon reachability and a fleet summary in one line.

`tm services` reports daemon status from a manifest. It finds trusty-search by
calling `search.health` on its Unix socket, so the daemon counts as running
only when the socket answers.
