# tool_proxy: Arm B proxy MCP server (#13697)

Study tooling for the MCP tool-loading study, [#13697](https://github.com/bobmatnyc/trusty-tools/issues/13697). It is not a product feature. Design: the Arm B design comment on #13697, with the Architect's rulings of 2026-12-17 21:43Z.

In Arm B, a runner loads this one stdio MCP server instead of trusty-memory, trusty-mpm, trusty-search and trusty-review. The proxy starts those four servers itself and lists their tools once. The runner sees five small tools. It discovers a tool by name and one line, asks host policy for it, and calls it through the proxy, which runs the deny check again at the call.

Python 3.11 or later, standard library only. Nothing is built.

Size marks: **measured** means a test or the metrics file produced the number; **estimated** means it was not produced by this proxy.

## The five tools

A tool id is `<server>__<tool>`, where `<server>` is the key in the servers config. Every proxy failure is a result with `isError: true` whose text is JSON with a `code`.

| Tool | Input | Result | Error codes |
|---|---|---|---|
| `tool_index` | `server` (optional) | `{tools:[{id, line}]}`. `line` is the first non-blank description line, cut to 100 characters. Never a schema. A server that did not start is listed under `unavailable` with `partial: true`. | `bad_arguments` |
| `tool_describe` | `id` | `{id, server, tool}`, where `tool` is the upstream definition exactly as declared | `unknown_tool`, `denied`, `policy_unreadable`, `backend_unavailable` |
| `tool_load` | `id`, `reason` | Deny check; on allow, marks the id loaded and returns `{decision:"allow", id, rule, tool}` | same as `tool_describe` |
| `tool_check` | `id` | `{decision:"allow", id, rule}`. A deny is an error result. No side effect. | same as `tool_describe` |
| `tool_call` | `id`, `arguments` | Deny check again, then requires a prior `tool_load`, then forwards to the owning server. Returns that server's result unchanged, `isError` included. An upstream JSON-RPC error is returned as the same JSON-RPC error. | above plus `not_loaded`, `bad_arguments`, `backend_timeout` |

`tools/list` always returns the same five tools, and the proxy never sends `list_changed`. A runner that lists tools once per run (Trusty Code) can still call any loaded tool, because the call goes through `tool_call`.

## Running it

```
python3 scripts/tool_proxy/tool_proxy.py --servers <study-dir>/servers.json \
    --policy <study-dir>/policy.toml --metrics-dir <study-dir>/metrics --run-label c2-armb-w1
```

| Flag | Environment | Default |
|---|---|---|
| `--servers FILE` | | required; exit 2 if unusable |
| `--policy FILE` | | none: every tool is denied |
| `--metrics-dir DIR` | `TOOL_PROXY_METRICS_DIR` | none: no metrics written |
| `--run-label LABEL` | `TOOL_PROXY_RUN_LABEL` | `run` |
| `--call-timeout S` | | 120 |
| `--start-timeout S` | | 60 |

### Servers config

The upstream commands are configuration, so one proxy runs on macOS and on a Linux build host. The file uses the `.mcp.json` shape; only stdio servers are accepted. The launch lines below are the ones tm uses (`builtin_server_entry` in `crates/trusty-mpm/src/core/mcp_config.rs`). trusty-mpm and trusty-search also need their daemons running; start those with `scripts/sandbox_daemon.sh` and `scripts/sandbox_search_daemon.sh`.

```json
{"mcpServers": {
  "trusty-memory": {"command": "trusty-memory", "args": ["serve", "--stdio"]},
  "trusty-mpm":    {"command": "trusty-mpm",    "args": ["serve", "--stdio"]},
  "trusty-search": {"command": "trusty-search", "args": ["serve"]},
  "trusty-review": {"command": "trusty-review", "args": ["serve", "--stdio"]}
}}
```

Each entry may also carry `env` (string values) and `cwd`.

## Policy file

TOML, named by `--policy` and nothing else. Keep it in the study's own config directory. The proxy has no default location and never reads the tm owner file or any fleet config.

```toml
[tools]
allow = ["trusty-*__*"]
deny  = ["trusty-review__*"]  # e.g. the tool behind the study's denied-request workflow
```

- Globs (`fnmatch`) are matched against the tool id. Deny wins. An id that matches no allow glob is denied with rule `no_allow_match`; an empty `allow` denies everything.
- The file is read on every check, so an edit applies at the next call, including to a tool already loaded.
- A missing `--policy`, a missing or unreadable file, invalid TOML, an unknown key or a wrong type gives `policy_unreadable` and denies. It never allows.
- The check sees the tool id only: not the arguments, the caller or the runner.

## Metrics file

One JSON line per request in `<metrics-dir>/tool-proxy-<run-label>.jsonl`. Argument values are never logged; `tool_load`'s `reason` is.

| Field | Meaning |
|---|---|
| `ts`, `run_label` | Unix time; the label |
| `method`, `tool`, `id` | JSON-RPC method; proxy tool for `tools/call`; the tool id argument |
| `kind` | `call_through` for `tool_call`, `discovery` for the other four, `protocol` for `initialize`, `tools/list` and the rest. Report `call_through` bytes and round trips apart (Architect ruling 1). |
| `request_bytes`, `response_bytes` | Wire bytes: the whole JSON-RPC request line and response line as UTF-8, with JSON-RPC envelope, result keys and JSON string escaping; newline excluded |
| `content_text_bytes` | UTF-8 bytes of the `text` items in the result's `content`, unescaped: the text the model receives. 0 for a JSON-RPC error response. For `tool_call` it counts the upstream result's text. |
| `round_trips` | 1 per record (runner to proxy) |
| `upstream_round_trips`, `upstream_ms` | `tool_call` only: forwarded calls and their latency |
| `decision`, `rule`, `code`, `is_error`, `reason` | Deny-check outcome and error code, when there is one |
| `ms` | Proxy time for the request |

In a live run, `response_bytes` of the `tools/list` record is the wire size of the proxy's tool list. For `tool_index`, `content_text_bytes` is the index text the model reads and `response_bytes` is that text after JSON escaping plus the envelope; against the test stub they are 488 B and 635 B (request id 1). Neither field is the size the runner sends to the model API, which re-encodes the tool list in its own format.

A record that cannot be written is never dropped silently. An unwritable metrics target at startup exits 2. A write that fails mid-run is reported on stderr; from then on the proxy answers every request with a JSON-RPC error and exits 1 at end of input, so the run is visibly invalid.

## Pointing each runner at it

Every step is a config file the runner already reads, placed in a study-only directory. No change to tm, Trusty Code or any production service. The proxy's server key is `tool-proxy`, so none of the four managed server keys is touched.

1. **Plain Claude Code.** Run with `--mcp-config <study-dir>/proxy.json --strict-mcp-config`. The strict flag skips every other MCP source, so the four servers are not loaded.

   ```json
   {"mcpServers": {"tool-proxy": {"type": "stdio", "command": "python3", "alwaysLoad": true,
     "args": ["<repo>/scripts/tool_proxy/tool_proxy.py", "--servers", "<study-dir>/servers.json",
              "--policy", "<study-dir>/policy.toml", "--metrics-dir", "<study-dir>/metrics",
              "--run-label", "c2-armb"]}}}
   ```

   `alwaysLoad: true` keeps the five tools out of tool search. Taken from the Claude Code MCP docs; not yet run.

2. **trusty-mpm PM.** Put the same `tool-proxy` entry in the user-scope `mcpServers` of the study's own config directory, and remove the four servers with `deniedMcpServers` in a settings file in that directory:

   ```json
   {"deniedMcpServers": [{"serverName": "trusty-memory"}, {"serverName": "trusty-mpm"},
                         {"serverName": "trusty-search"}, {"serverName": "trusty-review"}]}
   ```

   Not verified. tm adds the four to every launch as its never-deny floor, so this relies on Claude Code applying the deny. Architect ruling 2: one launch on the Linux build host checks it; if tm does not start cleanly, the tm runner is reported as not measurable. Never edit the owner file or the fleet config for this.

3. **Trusty Code.** Give it a study-only `servers.toml` that lists only the proxy. Trusty Code loads only configured servers, so the four are absent. It reads `<home>/.trusty-tools/mcp/servers.toml` (`crates/trusty-mcp/src/config/file.rs`); how the study run supplies a study-only home is the runner harness's choice and is not verified here.

   ```toml
   [[servers]]
   name = "tool-proxy"
   [servers.transport]
   type = "stdio"
   command = "python3"
   args = ["<repo>/scripts/tool_proxy/tool_proxy.py", "--servers", "<study-dir>/servers.json",
           "--policy", "<study-dir>/policy.toml", "--metrics-dir", "<study-dir>/metrics", "--run-label", "tcode-armb"]
   ```

## Sizes

| Item | Bytes | Mark |
|---|---|---|
| Proxy `tools/list`: the five tool definitions, compact JSON | 1,893 | measured (`test_tools_list_returns_exactly_five_tools`) |
| Proxy `tools/list` response line | 1,937 | measured (same test) |
| `tool_index` text against the 7-tool test stub | 488 | measured (`test_tool_index_lists_every_upstream_tool_with_one_short_line`) |
| Name plus one line for the 127-tool Arm A set | 16,673 | estimated for this proxy: computed in Part 1 from the C2 capture, without this proxy's `<server>__` prefix and JSON keys |

## Tests

```
python3 -m unittest discover -s scripts/tool_proxy/tests -v
```

The tests run the proxy as a subprocess against `tests/stub_upstream.py`. They start no real trusty server and no agent runner. The two `MEASURED` lines on stderr are the size figures above.
