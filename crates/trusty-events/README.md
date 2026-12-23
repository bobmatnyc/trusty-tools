# trusty-events

`trusty-events` is the trusty-* event bus daemon: one Unix socket for `HarnessEvent` ingest and `events.subscribe`, a bounded ring and a day-rotated NDJSON log.

Set it up and configure it through the Architect: run the installer, then `tm architect`. The commands below are the manual route, kept for reference.

[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)

The event bus for the trusty-* tools, run as its own daemon. Producers push
`HarnessEvent` frames to it; readers subscribe to the ordered stream.

Design: [DOC-73](../../docs/specs/DOC-73-unified-mpm-code-agents-dashboard.md) §4.

## Install and run

trusty-events is internal and optional. It is not published to crates.io
(owner ruling 2026-10-02),
so `tctl install` and `tctl upgrade` skip it. With the binary on `PATH`, run:

```bash
trusty-events serve
```

`serve` takes `--socket`, `--log-dir`, `--retain-days` (default 7) and
`--ring-capacity` (default 8192). Logs go to stderr; set `RUST_LOG` to change
the level.

With the binary on `PATH`, `tctl start trusty-events` writes its LaunchAgent
and starts it, and `tctl stop trusty-events` and `tctl restart trusty-events` manage it.
`tctl status` takes no member; it prints the one-line stack summary.
`tm doctor` reports the socket in its `events` row, and the console lists it
as Trusty Events. A host
without the bus is a supported setup: the row reads
`info: trusty-events: not installed (internal, optional)`.

## The socket

One Unix socket, `<data dir>/trusty-events/trusty-events.sock`, mode `0600`,
peer uid checked. It never binds TCP. Clients resolve the path with
`trusty_common::control_bus::events_socket_path()`.

The first line of a connection decides what it is:

- **Producer.** Newline-delimited `HarnessEvent` JSON, the frames
  `trusty_common::control_bus::PushClient` writes. A malformed line is logged
  and skipped; a line over 1 MiB, or 60 s without a complete line, ends that
  connection.
- **Reader.** One JSON-RPC request for `events.subscribe { since_seq, filters }`
  with `"stream": true`, answered as a stream of `SubscribeItem`s. With
  `since_seq` set, the bus replays every retained event after it, from the
  log and then the ring, and then streams live events. A missed event is never
  skipped silently: the stream carries `Gap { skipped }` instead. Resubscribe
  with `since_seq` set to the last `seq` you hold and `since_id` set to that
  event's id to recover from the log. A non-zero `since_seq` without
  `since_id`, or with an id the bus does not hold at that `seq` (a crash can
  make it hand a `seq` out twice), is refused; resubscribe with `since_seq: 0`.

The wire contract lives in `trusty_common::control_bus`. This crate's Rust API
is internal to trusty-* and carries no stability promise; no other workspace
crate links it.

## Storage

The bus assigns one `seq` to each event it accepts and appends the event to a
day-rotated NDJSON file under `<data dir>/trusty-events/event_log/`, keeping 7
days, and never deletes the newest file that holds an event. On start it
reads that file and continues `seq` from there. The
console's old `trusty-console/event_log/` directory is not read.

## Durable queue

The same socket serves a per-recipient queue stored in
`<data dir>/trusty-events/queue/queue.redb`:

- `events.queue.publish { recipient, message_id, payload, not_before_unix? }`
  stores a message. `not_before_unix` is UTC epoch seconds; a past time is
  sent at once, and more than 400 days ahead is refused.
- `events.queue.stream { recipient }` sends each message when it is due.
- `events.queue.ack { recipient, message_id }` marks it delivered.
- A send not acked within 30 s is sent again after a backoff of 5 s doubling
  to 5 min, less up to 20% jitter. After 5 unacked sends the message is
  `dead`.
- `events.queue.list { recipient? }` and `trusty-events queue list` show, per
  recipient, the pending count, the oldest pending age, attempts, last error
  and dead letters.
- `events.queue.redrive { recipient, message_id }` queues a dead letter again
  under the same id. A queued or delivered message is left as it is. An id
  with no record is refused, because prior acceptance cannot be checked.

An acked message keeps its id and a content digest for 7 days. Dead letters
stay until redriven.

## Exit status

| Exit | When |
|---|---|
| 0 | SIGTERM or SIGINT: stops assigning `seq`, lets the log writer drain (up to 5 s), removes the socket |
| 1 | Another process serves the socket; the socket cannot be bound; the log directory cannot be opened; a log write or rotate failed; the log writer did not drain within 5 s at shutdown; accept failed 64 times in a row (about a minute) |
| 2 | Usage error |

### Under launchd

The LaunchAgent `tctl` writes runs `trusty-events serve` with
`KeepAlive` set, so launchd restarts it after any exit, at most every 10 s
(`ThrottleInterval`). `tctl stop trusty-events` unloads the job, so it stays
stopped. If another
`trusty-events` already serves the socket, for example one started by hand,
the launchd copy exits 1 and launchd starts it again after its throttle
interval (10 s). Each attempt costs one process start, one connect
to the live socket, and one stderr line. The attempt binds nothing and opens
no log, because the socket is taken before the log, so it never writes beside
the live instance. When the other instance exits, the next attempt binds and
serves. Stop the hand-started copy to end the loop.

## License

MIT
