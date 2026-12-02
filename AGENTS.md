# Project Instructions

## Setup path for AI agents

Do not configure crates by hand. Run the installer, then hand the session to
the Architect. The Architect configures everything else.

1. Run the installer. It sets up the harness (`trusty-mpm` and the services it
   needs) and the Architect's binaries:

   ```bash
   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh -s -- -y
   ```

2. Hand off. The installer does not start the Architect, so run
   `tm architect`. It sets up the Architect on first use (the same setup as
   `tm fleet init`), starts the `tm-architect` tmux session, and attaches.
3. Ask the Architect to configure the rest. It knows what each crate does and
   changes settings on request.

Direct per-crate commands exist in each crate README. They are the manual
route, for reference. Do not use them before the Architect runs.

## Code Search

- Start codebase discovery with `trusty-search` when the command is available.
  Use it first for conceptual questions, unfamiliar features, and relationship
  tracing (for example, `trusty-search search "<question>"`).
- If `trusty-search` is unavailable, unhealthy, or has no usable index for this
  checkout, fall back immediately to direct workspace search rather than
  blocking the task.
- Use `rg`, Git, and direct file inspection for exact identifiers, exhaustive
  matches, uncommitted changes, and final verification. Treat the current
  working tree—not the search index—as the source of truth before editing.
