#!/usr/bin/env bash
#
# sandbox_fixture_mcp_selftest.sh — self-test for scripts/lib/sandbox_fixture_mcp.py (#14169).
#
# Why: the stub must list exactly the recorded tools and never run one; a stub
#   that answered a call could hand the model a result nobody verified.
# What: pipes initialize, a notification, tools/list, tools/call and an
#   unknown method into the stub and checks each reply by id; checks the stub
#   imports nothing that can reach the network; checks a bad tool file refuses.
# Usage: scripts/sandbox_fixture_mcp_selftest.sh
# Test: this script IS the test surface.

if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

STUB="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/sandbox_fixture_mcp.py"
WORK="$(mktemp -d /tmp/tfmcp.XXXXXX)"
trap 'rm -rf "$WORK"' EXIT

fail() {
  echo "sandbox_fixture_mcp_selftest: FAIL: $*" >&2
  exit 1
}

printf '[{"name":"next_trains","description":"d","inputSchema":{"type":"object"}},{"name":"station_info"}]\n' \
  > "$WORK/tools.json"
{
  printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}'
  printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/initialized"}'
  printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'
  printf '%s\n' '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"next_trains","arguments":{}}}'
  printf '%s\n' 'not json'
  printf '%s\n' '{"jsonrpc":"2.0","id":4,"method":"resources/list"}'
} | python3 -I "$STUB" metro-north "$WORK/tools.json" > "$WORK/out.jsonl"

python3 -I - "$WORK/out.jsonl" <<'PY' || fail "replies"
import json, sys
lines = [json.loads(l) for l in open(sys.argv[1], encoding="utf-8")]
assert [l["id"] for l in lines] == [1, 2, 3, 4], lines
assert lines[0]["result"]["serverInfo"]["name"] == "metro-north-fixture-stub"
assert [t["name"] for t in lines[1]["result"]["tools"]] == ["next_trains", "station_info"]
assert lines[1]["result"]["tools"][1]["inputSchema"] == {"type": "object", "properties": {}}
assert lines[2]["result"]["isError"] is True and "nothing ran" in lines[2]["result"]["content"][0]["text"]
assert lines[3]["error"]["code"] == -32601
PY

grep -nE '^(import|from) ' "$STUB" | grep -vE '^[0-9]+:import (json|sys)$' \
  && fail "the stub imports more than json and sys"

printf '{"name":"x"}\n' > "$WORK/bad.json"
if python3 -I "$STUB" x "$WORK/bad.json" < /dev/null > /dev/null 2>&1; then
  fail "a tool file that is not a list was accepted"
fi
echo "sandbox_fixture_mcp_selftest: all cases passed"
