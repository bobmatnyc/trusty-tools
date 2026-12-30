# trusty-mcp

A library used by the trusty-* MCP servers for shared JSON-RPC 2.0 and MCP protocol primitives: request and response envelopes, the stdio dispatch loop, OpenRPC document building and the daemon-bridge startup guard.

Nothing to configure here. Setup of the tools that use it goes through the Architect: run the installer, then `tm architect`.

Shared JSON-RPC 2.0 / MCP protocol primitives for the trusty-* ecosystem.

Every trusty-* MCP server speaks the same line-delimited JSON-RPC over stdio and
advertises the same `rpc.discover` document. This crate holds that one
implementation so a parse-error fix or a `serverInfo` change lands once.

## What's here

| Module | Surface |
|---|---|
| (crate root) | `Request`, `Response`, `JsonRpcError`, `error_codes`, `initialize_response`, `run_stdio_loop` |
| `service` | `ServiceDescriptor` — the registration contract a linked service implements to contribute tools to a merged OpenRPC document |
| `openrpc` | `OpenRpcBuilder`, `discover_response` — build the `rpc.discover` manifest |
| `daemon_bridge` | `DaemonBridgeConfig`, `ensure_daemon_up` — probe/spawn/poll a service's HTTP daemon before entering the dispatch loop. Behind the default `daemon-bridge` feature |
| `single_flight` | `StartLock`, `ensure_daemon_up_single_flight` — `flock(2)`-guarded variant so N concurrent bridge processes start exactly one daemon. Behind the default `daemon-bridge` feature |
| `daemon_bridge_json_rpc` | `UdsBridgeConfig`, `DaemonBridgeJsonRpc`, `run_stdio_bridge` — the shared stdio↔UDS JSON-RPC forwarder. **Feature-gated**, see below |
| `bin/trusty-mcp` | `trusty-mcp <service>` — the stdio MCP bridge binary, driving the forwarder against a trusty daemon's socket. **Feature-gated**, see below |

## Features

| Feature | Default | What it turns on |
|---|---|---|
| `daemon-bridge` | on | The `daemon_bridge` and `single_flight` modules, and with them the crate's only dependency on `reqwest`. A consumer that needs only the JSON-RPC wire types sets `default-features = false` (#13964) |
| `daemon-bridge-json-rpc` | off | The `daemon_bridge_json_rpc` module, and with it the crate's only dependency on `trusty-common` (its `uds` feature) |

Everything else in this crate is pure `serde` / `tokio`, plus `reqwest` under `daemon-bridge`. The
forwarder needs `trusty_common::uds`'s framed client, and that is a much heavier
edge than a crate every MCP server links should carry unconditionally — so it is
opt-in and the default rlib stays as lean as it is. Prove the edge is
gated:

```bash
cargo tree -p trusty-mcp -e features -i trusty-common
# error: package ID specification `trusty-common` did not match any packages
cargo tree -p trusty-mcp -e features -i trusty-common --features daemon-bridge-json-rpc
# trusty-common v0.47.2 … └── trusty-mcp feature "daemon-bridge-json-rpc"
```

The feature also builds the `trusty-mcp` binary below — `required-features` on
the `[[bin]]`, so a default-featured `cargo check` simply has no such target.

## The `trusty-mcp <service>` binary

A stdio MCP bridge to a trusty daemon that answers MCP on its own Unix socket.
Today that is trusty-memory. An MCP client config names this binary and the
service.

The binary needs the `daemon-bridge-json-rpc` feature. Without it,
`cargo install` finds no binary to install.

```bash
cargo install trusty-mcp --features daemon-bridge-json-rpc --locked
# or, from a checkout of this repository:
cargo install --path crates/trusty-mcp --features daemon-bridge-json-rpc --locked

trusty-mcp memory          # or trusty-mcp trusty-memory
```

For trusty-search run `trusty-search serve`, and for trusty-analyze run
`trusty-analyze mcp`. Their daemons do not answer MCP on the socket, so this
binary does not bridge to them (#14428).

It resolves the socket with `trusty_common::daemon_socket_path(<app>)` — the
same call the daemon makes to decide where to bind — and runs
`run_stdio_bridge`. Two things it deliberately does not do:

- **It starts nothing.** No probe, no spawn, no lock; a daemon's readiness guard
  stays that daemon's own. A request that arrives with nothing listening comes back as a
  JSON-RPC error carrying the request's own id — never silence, because an
  unmatchable answer is a hang to the client.
- **It writes nothing to stdout but JSON-RPC.** The usage text, the startup line
  and every failure go to stderr, a `--help` included.

| Exit | Meaning |
|---|---|
| 0 | stdin reached EOF, which is how an MCP client says stop — or `--help` |
| 1 | the socket path could not be resolved, or stdin/stdout failed |
| 2 | usage error: no service, an unknown or removed service, or an extra argument |

The streaming-method list and frame budget in `SERVICES` are a second copy of
the daemon's own constants — importing them would pull trusty-memory into this
crate's build for one array and one integer.
`the_table_matches_each_daemons_own_constants` reads that crate's source and
fails on drift, which is the case that goes silent otherwise.

Two names sit close together and are not the same thing. `daemon_bridge` probes
and spawns a service's **HTTP** daemon before the dispatch loop starts.
`daemon_bridge_json_rpc` is the loop itself, forwarding each request to a daemon
over a **Unix socket**. A consumer can want either without the other.

## History

These types lived in `trusty_common::mcp` (and, before that, in a standalone
`trusty-mcp-core`) until they were extracted again. `memory_rpc` did not come along: it resolves the
trusty-memory daemon's address through `trusty_common::daemon_addr`, so it
stays in `trusty-common` as `trusty_common::memory_rpc`.

There is deliberately no re-export shim in `trusty-common` —
`trusty_common::mcp` no longer exists.

## Testing

```bash
cargo test -p trusty-mcp --all-features --no-fail-fast
```

`--all-features` matters here: a bare run compiles `daemon_bridge_json_rpc` out
and its tests never execute.
