# trusty-tools documentation

Welcome to the documentation for **trusty-tools**, a unified Rust workspace that
consolidates the entire trusty-* AI tooling ecosystem — shared libraries,
daemon/MCP servers, the
[MPM orchestration platform](https://trustytools.dev/tools/trusty-mpm#mpm--multi-agent-project-manager),
and supporting tools, all co-located under one Cargo workspace.

This book is built from the `docs/` tree. Product documentation may use a
`docs/<product>/` index, while lightweight packages can rely on their in-crate
README and rustdoc. Cross-cutting behavior contracts live in
[`docs/specs/`](specs/README.md), and architectural decisions live in
[`docs/adr/`](adr/README.md).

## Start here

Setup takes three steps. You do not configure any crate by hand.

1. **Run the installer.** It sets up the harness (`trusty-mpm` and the
   services it needs) and the Architect's files. It does not start a session.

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

The direct `tctl install` route is the manual route, in
[Install and Run trusty-mpm](getting-started/install-and-run-tm.md#manual-route-tctl-install).

## How this book is organized

- **Architecture Decisions** — workspace-wide ADRs (Nygard format). The bar for
  writing one is *architecturally significant **and** costly to reverse*.
- **Product sections** — extended user, developer, research, and measurement
  material where a crate README alone would be too dense.
- **Package map** — the [workspace package and code map](reference/crate-map.md)
  links every Cargo package to its source, targets, and documentation.
- **Historical evidence** — dated research, plans, sessions, audits,
  regression snapshots, and changelogs retain the state they recorded.

## Conventions

- Workspace-wide decisions live in [`docs/adr/`](adr/README.md); crate-specific
  decisions live in `docs/<crate>/decisions/`.
- Each top-level package's `README.md` and rustdoc stay **in-crate**. Extended
  product documentation lives here when needed. See the
  [documentation layout](reference/documentation-layout.md).

For build commands, conventions, and the full crate inventory, see the
workspace `CLAUDE.md` at the repository root and the project
[README on GitHub](https://github.com/bobmatnyc/trusty-tools).
