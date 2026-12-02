# 0078. Installer does deterministic installation; the Architect does configuration that needs judgment

- **Status:** Accepted
- **Date:** 2026-12-02
- **Scope:** Workspace-wide
- **Reversibility Cost:** **Low.** The rule assigns setup steps to one of two actors. It changes no data format or command.
- **Decision Drivers:** one entry path for a person or an AI agent; a setup step with one right outcome should not need a conversation; a setting that depends on the user, the machine or the projects needs inference; no step should fall between the two actors.
- **Supersedes / Superseded by:** —

---

## Context

The project lead stated the rule on 2026-12-02: "Installer does all deterministic installation, architect handles inference based configuration and optimization".

The trusty 2.0 entry path has three steps: run the installer, run `tm architect`, and let the Architect configure the rest. Tracked in [#12441](https://github.com/bobmatnyc/trusty-tools/issues/12441).

Setup steps exist today in three places: the installer (`tctl install`), `tm install` and `tm fleet init`, and first-run prompts. The installer places the binaries and runs `tm content update`. It does not yet run `tm install` or `tm fleet init`, so a user reaches those through `tm architect`. [#12443](https://github.com/bobmatnyc/trusty-tools/pull/12443) changes the installer to run them.

## Decision

**D1. The installer does every deterministic step.** A step is deterministic when it has one right outcome for every user. The installer does it, unattended.

**D2. The Architect does the configuration that needs judgment.** It chooses and tunes settings from what it learns about the user, the machine and the projects.

**D3. Classification of the steps.**

| Actor | Steps |
|---|---|
| Installer | Binaries; instructional content (`tm content update`); `tm install` (agents, skills, output styles, defaults); `tm fleet init --no-launch` (the Architect project and its files, without starting a session) |
| Architect | Which projects to watch; per-project skills and agents; user preferences; tuning; which option of a configuration map entry to choose |

**D4. The handoff is `tm architect`.** The installer never launches a session. The user runs `tm architect`, which starts the Architect and attaches.

## Consequences

- A deterministic step the installer does not do is an installer gap. It is fixed in the installer, not documented as a manual step.
- A setting that needs the user's context is not given a default silently. The Architect asks, or infers, and then sets it.
- The installer stays unattended and repeatable. It never starts a session, so it can run in a script.
- The installer runs `tm install` and `tm fleet init --no-launch` after it places the binaries, so the entry path is two steps: run the installer, then `tm architect`.
- The configuration map in the Architect's `trusty-tools` skill marks each setting as set by the installer to a default or chosen by the Architect.

## Related Decisions

Vetted against prior ADRs on 2026-12-02:

- **ADR-0077 (Features with semantic options ship a preset, the CLI is the only writer):** Consistent. The installer ships the preset; the Architect chooses among options through the CLI.
- **ADR-0064 (Instructional content tracked separately from code):** Consistent. The installer places the content; this ADR does not change where it lives.
- **Issues:** [#12441](https://github.com/bobmatnyc/trusty-tools/issues/12441), PR [#12443](https://github.com/bobmatnyc/trusty-tools/pull/12443).
