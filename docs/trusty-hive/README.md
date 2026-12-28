# trusty-hive: design

trusty-hive is cross-session delegation and control on the Intent Ledger. The
Architect is the human interface, and grants are enforced there. trusty-hive is
a name for this work. No crate or repository carries it.

## Status

Nothing is built for trusty-hive. The design is at an early stage. This page
states what is decided and lists the rest as open. Decision records are in
[`decisions/`](decisions/).

## Current design

| Part | What is stated |
|---|---|
| Control plane | The Intent Ledger carries delegation and control across sessions. |
| Human interface | The Architect. |
| Authority | Grants are enforced at the Architect. |
| Modes | `run.mode: hive` is reserved in the trusty-cloud run result file. No producer writes it. `directed` mode is built first. |

## Existing specs that touch this ground

These specs are not trusty-hive designs. Whether trusty-hive adopts, changes or
replaces each rule is open.

| Source | What it states today |
|---|---|
| [DOC-82](../specs/DOC-82-portfolio-intent-ledger-dashboard.md) (draft) | A session writes only its own ledger store (LDG-3.6). The Architect writes only acknowledgements in a PM store. Section 9 describes sessions talking through the ledger, as a prototype. An outside reply carries no approval. |
| [DOC-92](../specs/DOC-92-il-pm-agent-channel.md) | The ledger is the channel between a PM and its agents. Agents get no general ledger write access. Session-to-session relays are a non-goal. |
| [ADR-0024](../adr/0024-subagents-in-process-only-assistants-communicate-not-delegate.md), amended by ADR-0058 | Assistants communicate with each other and do not delegate to each other. Sub-agents run in process and never delegate. |
| [ADR-0026](../adr/0026-credential-grants-do-not-survive-delegation.md) (not implemented) | A credential grant does not survive delegation. |
| [DOC-53](../specs/DOC-53-workstream-claim-drawer-convention.md) (draft) | Sessions note claims on work in trusty-memory. A claim is a signal and not a lock. |

## Open

- **Control plane.** The records and verbs for delegating, steering and stopping
  work in another session. How this fits DOC-92's non-goal on session-to-session
  relays. Transport across hosts.
- **Architect as human interface.** What the person sees, approves and overrides,
  and what happens while the Architect is unavailable.
- **Modes.** What `hive` mode does, and what `factory` mode does.
- **Claims.** How a session claims work, whether a claim locks, and how a claim
  ends.
- **Delegation and authority.** What a grant is, who issues it, how it is
  scoped, withdrawn and checked, and whether it passes to a delegate.
- **Audit.** What is recorded, who can read it and how long it is kept.
