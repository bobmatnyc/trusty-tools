# Project Instructions

## Setup path for AI agents

Do not configure crates by hand. Run the installer, then hand the session to
the Architect. The Architect configures everything else.

The Architect is the one fleet session per user. It watches the PM sessions of
the projects you name, relays between them and you, and does not implement.

1. Run the installer. It sets up the harness (`trusty-mpm` and the services it
   needs) and the Architect's files. It does not start a session:

   ```bash
   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh -s -- -y
   ```

2. Run `tm architect`, as the installer prints as its next step. It starts
   the Architect and attaches to it:

   ```bash
   tm architect
   ```

3. Ask the Architect to configure the rest. It knows what each crate does and
   changes settings on request.

If `tm architect sched` reports a missing `trusty-architect-sched` binary, run
`tctl install`. See "If the Architect is not available" in the
[README](README.md#start-here-the-architect-is-the-way-in).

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

## Trusty Tools branding

Use the friendly orange robot for new Trusty Tools brand artwork. See the
[asset guide](assets/README.md) for the default avatar, icons and illustrations.
