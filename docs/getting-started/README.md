# Getting Started with trusty-tools

This directory contains onboarding guides for engineers new to trusty-tools and those migrating from previous platforms.

## Start here

Setup takes three steps. You do not configure any crate by hand.

1. **Run the installer.** It sets up the harness (`trusty-mpm` and the
   services it needs) and the Architect's binaries.

   ```bash
   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
   ```

2. **Hand off to the Architect.** The installer does not start the Architect.
   Run `tm architect`. On a machine with no Architect, it runs the same setup
   as `tm fleet init`, starts the `tm-architect` tmux session and attaches.
3. **The Architect configures everything else.** It knows which crate does
   what, and it changes settings for you on request.

The installer does all deterministic installation. The Architect does the
configuration and optimization that need judgment
([ADR-0078](../adr/0078-installer-does-deterministic-installation-the-architect-does-configuration-that-needs-judgment.md)).

## Guides

- **[Install and Run trusty-mpm (tm) on Your Laptop](install-and-run-tm.md)**
  The three-step path, then the manual route (`tctl install trusty-mpm`) → prerequisites → detailed steps → troubleshooting.

- **[claude-mpm vs trusty-mpm — Differences & Install](claude-mpm-vs-trusty-mpm.md)**
  For Python `claude-mpm` users. Explains the structural differences (language, daemons, session model, MCP architecture), what's familiar, and the migration path.

- **[Let `tm` Create Your Project Clones](canonical-clones.md)**
  Why `tm run <owner>/<repo>` owns the clone at `~/trusty-mpm-projects/<owner>/<repo>`, and what to do with a flat or legacy checkout.

## Quick Links

- **I want to install:** → the three steps above, then [Install and Run trusty-mpm](install-and-run-tm.md)
- **I have a flat or legacy checkout:** → [Canonical clones](canonical-clones.md)
- **I'm coming from claude-mpm:** → [Differences & Install](claude-mpm-vs-trusty-mpm.md)
- **I want to understand architecture:** → [WHAT-IS-TRUSTY-MPM.md](../../content/instructions/docs/WHAT-IS-TRUSTY-MPM.md) and [ARCHITECTURE-MEMORY-SESSIONS-SEARCH.md](../../content/instructions/docs/ARCHITECTURE-MEMORY-SESSIONS-SEARCH.md)
- **I want the full crate index:** → [Root README](../../README.md#installation)
