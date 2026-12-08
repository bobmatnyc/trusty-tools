# trusty-embedderd

A library used by trusty-search: the unified ONNX embedding daemon with stdio and Unix-socket transports and a batch queue. The `trusty-embedderd` binary is built by trusty-search.

Nothing to configure here. Setup of the tools that use it goes through the Architect: run the installer, then `tm architect`.

Standalone ONNX embedding daemon for trusty-tools (issue #164 consolidation).

## Purpose

Runs the `AllMiniLML6V2Q` (all-MiniLM-L6-v2 INT8) model in a dedicated process
so trusty-search and other consumers can embed texts without loading the ONNX
runtime into their own RSS budget. Decouples crash domains: a jetsam OOM kill
of trusty-search doesn't destroy the model state.

Two transports share a single `BatchQueue` and a single ONNX session:

- **stdio** (`--stdio`): sidecar mode — JSON-RPC 2.0 over piped stdin/stdout.
  This is the **default auto-spawn transport** when `trusty-search start` spawns
  `trusty-embedderd` as a supervised child process (issue #110 Phase 2).
- **UDS** (`--socket /path`): low-latency in-host transport via a hardened Unix
  domain socket, for a daemon the operator manages themselves.

A third, **HTTP** (`--http addr:port`), was retired in #6289 — this daemon binds
no TCP port. See "HTTP mode — removed" below.

### AL2023 / glibc < 2.38 hosts (issue #2222)

This crate is not installed standalone — it is bundled and built as part of
`cargo install trusty-search` (see `crates/trusty-search/src/bin/trusty-embedderd.rs`).
Its `bundled-ort` feature is on by default and links a static ONNX Runtime
build that requires glibc >= 2.38. On Amazon Linux 2023 (glibc 2.34) or any
other glibc < 2.38 host, install trusty-search with
`--no-default-features --features load-dynamic` instead (or use the prebuilt
AL2023 GitHub Release tarball for your architecture — `x86_64-linux-al2023`,
or `aarch64-linux-al2023` on Graviton) — see
`crates/trusty-search/README.md`'s "AL2023 / glibc < 2.38 hosts" section for
the full instructions. On a mismatched host, startup now fails immediately
with an explicit glibc-version error instead of hanging for up to
`TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS` (default 180 s).

## Running the daemon

### Stdio sidecar mode (default for trusty-search auto-spawn)

`trusty-search start` spawns `trusty-embedderd --stdio` automatically and
communicates via piped stdin/stdout. No manual setup needed.

When used as a sidecar the lifecycle is implicit: when the parent closes its
write end of the pipe (on exit), the child's stdin reaches EOF and the daemon
exits cleanly with code 0. No explicit kill signal needed.

You can also run it manually for testing the stdio transport. As of #1318 this
crate is **library-only** — the `trusty-embedderd` binary is produced solely by
`trusty-search`, so run it via that crate's bundled bin target:

```bash
# The parent side must write JSON-RPC frames to stdin and read responses from stdout.
# Logs always go to stderr — stdout is reserved for JSON-RPC frames.
cargo run -p trusty-search --bin trusty-embedderd -- --stdio
```

### UDS mode

```bash
cargo run -p trusty-search --bin trusty-embedderd -- --socket /tmp/trusty-embedderd.sock
```

The socket's directory is held at `0700` and the socket itself at `0600`, and
every accepted connection is checked against this process's own uid before a
byte is read.

### HTTP mode — removed (#6289)

`--http` bound `127.0.0.1:7890` and did so by default. It is retired under
[ADR-0032](../../docs/adr/0032-no-service-owns-http-console-is-the-only-http-surface.md):
no trusty-\* service owns an HTTP surface, and `trusty-console` is the only
one. Passing the flag now fails at startup with a message saying so. Use
`--socket` for a manually managed daemon; `TRUSTY_EMBEDDERD_ADDR` is inert.

All logs are written to **stderr**. Stdout is reserved for JSON-RPC frames in
`--stdio` mode and is never written to in UDS mode.

## CLI flags

| Flag | Default | Env var | Description |
|---|---|---|---|
| `--stdio` | off | — | Stdio sidecar mode. Mutually exclusive with `--socket`. |
| `--socket <path>` | none | `TRUSTY_EMBEDDERD_SOCKET` | Path for the UDS socket. |
| `--http <addr>` | — | — | **Removed (#6289).** Accepted only so the daemon can refuse it by name; see above. |

Exactly one of `--stdio` and `--socket` is required — there is no default
transport, because the default used to be a TCP listener.
| `--batch-size <n>` | 64 | `TRUSTY_EMBED_BATCH_SIZE` | Max texts per ONNX batch. |
| `--batch-window-ms <ms>` | 10 | `TRUSTY_EMBED_BATCH_WINDOW_MS` | Coalescing window for concurrent requests. |

## Wire protocol (stdio and UDS transports)

Both stdio and UDS use **newline-framed JSON-RPC 2.0**. Each request and
response is a single JSON object terminated with `\n`.

### Request

```json
{"jsonrpc":"2.0","method":"embed","params":{"texts":["hello world","fn foo()"]},"id":1}
```

### Success response

```json
{"jsonrpc":"2.0","result":{"embeddings":[[0.1,0.2,...],[0.3,0.4,...]]},"id":1}
```

Each inner array has 384 elements (AllMiniLML6V2Q output dimension).

### Error response

```json
{"jsonrpc":"2.0","error":{"code":-32603,"message":"ort session failed"},"id":1}
```

## HTTP endpoints

### `GET /health`

Liveness probe. Returns HTTP 200 with:

```json
{"status": "ok", "model": "AllMiniLML6V2Q", "dim": 384}
```

### `POST /embed`

Embed a batch of texts.

Request body (`Content-Type: application/json`):

```json
{"texts": ["hello world", "fn authenticate() {...}"]}
```

Response body:

```json
{"vectors": [[0.1, 0.2, ...], [0.3, 0.4, ...]]}
```

Each inner array has 384 elements. An empty `texts` array returns an empty
`vectors` array.

## Integration with trusty-search

### Default (auto-spawn, stdio sidecar — Phase 2)

`trusty-search start` auto-spawns `trusty-embedderd --stdio` when `TRUSTY_EMBEDDER`
is unset. **`trusty-embedderd` is now bundled inside the `trusty-search` install**,
so one command installs both binaries:

```bash
cargo install trusty-search --locked   # installs trusty-search AND trusty-embedderd
trusty-search start                    # auto-spawns trusty-embedderd --stdio, supervised
```

As of #1318 (single-owner-per-binary) the `trusty-embedderd` **binary** is no
longer produced by this crate standalone — it is installed solely via
`cargo install trusty-search` (the host that bundles and supervises it). This
crate is still published to crates.io as a **library** for dependent crates.

Override with `TRUSTY_EMBEDDER=in-process` to use the legacy in-process path.

### Manual UDS remote

```bash
trusty-embedderd --socket /tmp/my-embedderd.sock
TRUSTY_EMBEDDER=unix:/tmp/my-embedderd.sock trusty-search start
```

## License

[MIT License](LICENSE).
