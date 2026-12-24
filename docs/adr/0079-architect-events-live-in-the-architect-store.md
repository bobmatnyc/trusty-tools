# 0079. Architect events live in the Architect's own store; its methods are named `architect.*`

- **Status:** Accepted
- **Date:** 2026-12-24
- **Accepted:** 2026-12-24. The build has not started; nothing in the Decision is in the code yet.
- **Scope:** crate `trusty-architect`; its clients in `trusty-mpm` and `trusty-console`
- **Reversibility Cost:** High. Clients keep cursors into this event log and call these method names. Moving either later means migrating both.
- **Decision Drivers:** no change without its event and no event without its change; the Architect service works with no other daemon running; one process validates every write; the Architect releases without a `trusty-mpm` release
- **Supersedes / Superseded by:** Amends [ADR-0019](0019-unified-ipc-messaging-on-event-bus.md) for the Architect service only. Replaces parts of [DOC-82](../specs/DOC-82-portfolio-intent-ledger-dashboard.md) for the Architect store (Decision 4).
- **Tracking:** [#12025](https://github.com/bobmatnyc/trusty-tools/issues/12025)

## Context

Architect 1.0 is a service without a UI. It holds the Architect's tasks, decisions, blockers, sessions, goals and accounts. Clients send it commands and read its events. The Architect's own model session is one of those clients.

Today these records are plain files that several scripts and programs write. No single process checks every write, and a client cannot ask what changed since it last read.

Two earlier texts give this service a different shape:

- [ADR-0019](0019-unified-ipc-messaging-on-event-bus.md) puts all durable messages between sessions on the shared event bus. That bus is now the `trusty-events` daemon ([ADR-0065](0065-trusty-events-process-placement.md)).
- DOC-82 LDG-3.3 has the `trusty-mpm` daemon serve the Architect's records, under method names that start with `mpm.architect.`.

What `trusty-events` offers today:

- **A live feed with a durable log.** Ingest never waits for the disk. It passes each event to the log writer through a queue of 4,096 entries. When that queue is full, the event is counted as dropped and never reaches the log (`crates/trusty-events/src/bus.rs:300-310`). A reader is told of the gap (`crates/trusty-events/src/subscribe.rs:13-16`).
- **A durable queue for one recipient.** It commits a message before it reports success, so it does not drop messages this way. It removes the payload once the recipient accepts the message (`crates/trusty-events/src/queue/mod.rs:10-27`).

Both keep their data in the `trusty-events` process. Neither can share a transaction with records that another process stores.

## Decision

1. **One store.** The Architect service keeps its events, commands, replies and records in its own redb file. The `trusty-architect` daemon is the only process that opens it. That daemon is the existing `trusty-architect-sched`; no new process is added.

2. **One transaction.** The daemon writes a state change and its event in the same redb transaction. Both are stored, or neither is.

3. **The shared bus is optional.** `trusty-events` may later receive a copy of the events. The service never reads that copy back, and it works the same when `trusty-events` is stopped or not installed.

4. **The service hosts its own methods, named `architect.*`.** The `trusty-architect` daemon serves them on a local Unix socket. MCP clients reach them through a stdio bridge. For the Architect store, this replaces the following parts of DOC-82:

   | DOC-82 | Was | Now, for the Architect store |
   |---|---|---|
   | LDG-1.4, LDG-3.3 | The `trusty-mpm` daemon serves access | The `trusty-architect` daemon serves access |
   | LDG-3.3, method names | `mpm.architect.*`, with the router's `mpm.` prefix | `architect.*` |
   | LDG-1.7, LDG-3.2 | One JSON file per document, or JSONL per collection | redb; today's files become a copy |
   | LDG-9.4.7 | The Architect's MCP surface is the `architect_dashboard` tool | The `architect.*` methods |

   LDG-3.1 says that stores are never committed. The redb file and the committed text copy each follow their own rule:

   - The redb file is the store. It is never committed to git. The LDG-3.1 check, that `git status` shows nothing after a write, applies to this file.
   - After each redb transaction commits, the daemon writes a text export to today's file layout. The export is a copy, not the store. It stays committed to git as today. It is the rollback copy, and it keeps the history.

   The rest of DOC-82 stands. The record shapes, ids and validation rules do not change, and the one implementation stays in the `trusty-architect` crate (LDG-1.1). **The ledgers of project PMs stay with `trusty-mpm`**: their files, the `dbatg` methods and `tm dbatg` do not change.

5. **ADR-0019 is narrowed, not replaced.** Commands to the Architect service, and its replies and events, do not travel on the shared bus. ADR-0019 still holds for all other messages between PMs, agents and assistants. The service keeps two of its rules: a message is addressed to a role, not to a pane or process, and it is queued, then delivered, then processed.

6. **The old methods forward to the service.** The migration has a step in which all writers go through the `trusty-architect` daemon. Before that step, the `mpm.architect.*` methods work as they do today. From that step, they forward to the daemon. They never write the store or its files around it. When the daemon is down, they refuse with an error. Removing them is not part of Architect 1.0, and `trusty-mpm` keeps linking the `trusty-architect` crate.

This ADR does not fix the request and reply schemas, the order of the migration, or the rules for identity and approval. The Architect 1.0 design covers those.

## Consequences

**Good**

- A client that was offline reads every event after its last position, for as long as the log keeps them. No event is missing because the disk was slow.
- After a crash, the records and the event log agree.
- The service needs neither `trusty-events` nor `trusty-mpm` at run time.
- One process checks every write, whichever client sent it.

**Bad**

- The workspace has a second durable event log. It has its own sequence numbers, retention and gap handling, and these need their own tests.
- A reader that wants Architect events and bus events together must read two sources until a copy goes to the bus.
- redb refuses to open a file that another process has open for writing. Every writer, including scripts and hooks, must therefore go through the socket. When the daemon is down, writes fail with an error; they are never written around it. During the migration, a rollback switch can return all writers to the files together, with the daemon stopped; the switch is gone in 1.0.0.
- A redb file is binary, so it cannot be read or compared as text. After each commit the daemon writes the changed records to today's file layout. That copy is the rollback path. It is written after the commit, so a crash between the two leaves it one change behind until the daemon writes it again.
- The one-transaction rule covers a record only once that record is in redb. While events are in redb and some records are still in files, a crash can separate a change from its event.
- Two sets of method names exist. Architect 1.0 keeps both.

**Dependencies**

The crate gains two new dependencies, `redb` and `trusty-common`. `trusty-common` comes in for its Unix-socket support only, which is its `uds` feature. The crate uses nothing else from it. That support runs on `tokio`. The crate names `tokio` as a direct dependency only if a build shows that it must, with the smallest feature set and for this socket only.

- The crate must not depend on `trusty-mpm` or on any crate that reaches it (`crates/trusty-architect/tests/dependency_boundary.rs`). Neither dependency does, so that rule holds.
- The crate also limits its dependencies to a short approved list (`crates/trusty-architect/Cargo.toml:198-204`), which until now excluded `trusty-common`. This ADR adds both to that list.
- `trusty-common` always brings in `tokio` and `reqwest`. The crate has neither today, so its builds get larger. An Architect release now also needs a published `trusty-common` version that it can use.

**Follow-up**

- The console's health probe ([ADR-0035](0035-console-health-probe-aggregates-over-uds.md)) covers the new socket.
- DOC-82's text is brought in line when the methods move. Until then its header points here.

## Alternatives refused

- **Use the shared bus first, as ADR-0019 intends.** The live feed's log can lose events. The durable queue does not lose them this way, but it serves one recipient per message and removes the payload on acceptance, so it cannot replay history to several clients. With either one, a crash between the record write and the bus write leaves a change without its event. The service would also need `trusty-events` running, which ADR-0065 forbids for any daemon's own work.
- **Keep today's files and add one log file with more methods.** Clients could then follow changes. Every script would still write its own file, so no process would check all writes. A change and its log line would be two separate writes, and a crash could keep one without the other.

## Related Decisions

Vetted against `docs/adr/INDEX.md` on 2026-12-24:

- **ADR-0019 (Unified IPC messaging):** Extends; amends ADR-0019. Messages and events of the Architect service leave its scope. Its status is now "Amended by 0079".
- **ADR-0065 (`trusty-events` as its own daemon):** Consistent. Its rule that no daemon may need the bus for its own work is a reason for this decision. No crate links the bus library.
- **ADR-0005 (Shared harness event bus):** Consistent. Its telemetry envelope and bus do not change.
- **ADR-0031 and ADR-0032 (Unix sockets between services; console is the only HTTP surface):** Consistent. The service opens a Unix socket and no HTTP listener. Browsers reach it through `trusty-console`.
- **ADR-0035 (Console health probe):** Consistent. The new socket is one more service to probe.
- **ADR-0011 (`tctl` owns service lifecycle):** Consistent. No supervised process is added.
- **ADR-0058 (Trusty Code is independent):** Consistent. Trusty Code is a client of the service and depends on it for none of its own work.
- **ADR-0067 (Versioned palace format):** Consistent. It also commits related values in one redb transaction so that they cannot disagree.
- **ADR-0078 (Installer and Architect split):** Consistent. Which of the two does a setup step does not change.
- **ADR-0016 (Lead, PM, Assistant; Proposed):** Its text expects messages between these roles on the shared bus. If it is accepted, it must allow for the Architect service.
