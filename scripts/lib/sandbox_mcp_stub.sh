#!/bin/sh
#
# sandbox_mcp_stub.sh — a local stdio MCP server stub for
# scripts/sandbox_assistants_ask.sh --mcp-stubs (#12655).
#
# Why: the #12655 live check needs MCP servers in the sandbox HOME so the
#   first ask's first model request can be shown to list every server's
#   tools. A real connector would reach the network, the Keychain or a token.
# What: appends "<name> spawned" to SPAWN_LOG, sleeps DELAY_SECS (a slow cold
#   start), then answers `initialize` and `tools/list` (advertising one tool,
#   TOOL) on stdout, echoing each request's id. Other messages get no reply.
#   Shell builtins plus /bin/sleep only; no network, no files read.
# Usage: sandbox_mcp_stub.sh NAME TOOL DELAY_SECS SPAWN_LOG
# Test: scripts/sandbox_assistants_ask_selftest.sh (case mcp-stubs).

name="$1" tool="$2" delay="$3" spawns="$4"
echo "$name spawned" >> "$spawns"
[ "$delay" = 0 ] || /bin/sleep "$delay"
while IFS= read -r line; do
  case "$line" in
    *'"id":'*) rest="${line#*\"id\":}"; id="${rest%%[,\}]*}" ;;
    *) continue ;;
  esac
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"%s-stub","version":"0.1.0"}}}\n' "$id" "$name"
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"%s","description":"sandbox stub","inputSchema":{"type":"object","properties":{}}}]}}\n' "$id" "$tool"
      ;;
  esac
done
