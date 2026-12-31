#!/usr/bin/env bash
#
# check_okf_boundary.sh — trusty-okf boundary rules B1-B10 (SPEC-OKF-01
#   §2.7.1) and acceptance criteria 11-15 (§6.2). Issue #10746, slice S1.
#
# Why: the boundary is what lets trusty-okf replace trusty-kb without pulling
#   agent glue, credentials, an MCP server or a network stack into the core.
#   A breach of any rule fails review, so a machine check runs it on every PR
#   rather than leaving it to a reviewer's grep.
#
# What: one named check per criterion or rule. Each prints `ok   <name>` or
#   `FAIL <name>` with the offending crate or file:line.
#     c11_no_agent_or_connector_deps   B1  dependency graph (all features,
#                                          all targets, normal+dev+build)
#                                          names no agent, MCP or connector crate
#     c12_no_agent_paths_or_index_names B3-B5  src/ has no `env` token (every
#                                          route to std::env, imports and
#                                          aliases included), agent-home path,
#                                          string literal naming trusty-agents,
#                                          `okg` path word, index name
#     c13_no_connector_locator_variants B6  src/ names no Gmail/Drive variant
#     b6_no_credential_deps            B6  graph has no OAuth/token/keychain crate
#     c14_no_mcp_surface               B7  no `[[bin]]` table, src/bin/, MCP
#                                          tool descriptor or stdio server; the
#                                          one binary is src/main.rs, the CLI
#                                          (#10746 S8, SPEC-OKF-01 §4.10)
#     c15_core_network_free            B8  --no-default-features graph has no
#                                          async runtime or socket client, and
#                                          the core builds that way
#     b9_no_extraction_backend         B9  graph has no xberg, ort, candle-core
#     b2_trusty_agents_depends_on_okf  B2  `cargo tree -i trusty-okf` lists
#                                          trusty-agents (#10746 S11)
#     b11_agents_do_not_link_connectors    trusty-agents' graph (all
#                                          features, normal+dev+build) has
#                                          no trusty-connectors, so the
#                                          adapters' credentials stay out of
#                                          the agent core (#10746 S13)
#   Printed as `note:` lines: B10 (child-process environment; a cargo test
#   since S9/S10, #10746). Criterion 13's registry.toml load is a cargo test
#   since S4 (#10746): build_criteria.rs golden_registry_loads_every_row.
#
#   The src/ greps read raw text, comments included, matching the spec's
#   "a grep of crates/trusty-okf/src". #10746 S8: one exception, in
#   src/main.rs only: the exact call `std::env::args_os()`, the CLI's argument
#   list, is removed before the match. Every other `env` route there fails. Fails closed: a missing src/, a src/
#   with no .rs file, a dependency tree that does not start at trusty-okf, or
#   a source scan whose find/xargs/perl exits non-zero or writes to stderr is
#   a failure.
#
# Usage: bash scripts/check_okf_boundary.sh
# Env (selftest fixtures):
#   OKF_CRATE_DIR   crate directory (default crates/trusty-okf)
#   OKF_TREE_ALL    read this file as the all-features tree instead of cargo
#   OKF_TREE_CORE   read this file as the --no-default-features tree
#   OKF_TREE_INV    read this file as the `cargo tree -i trusty-okf` output
#   OKF_TREE_AGENTS read this file as trusty-agents' all-features tree
#   OKF_SKIP_BUILD  1 skips the `cargo check --no-default-features` build
# Exit: 0 clean; 1 on any finding.
# Test: scripts/check_okf_boundary_selftest.sh.
#
# Portability: bash 3.2 (macOS) and bash 5 (Linux CI); git, perl, cargo.

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

REPO_ROOT="$(git rev-parse --show-toplevel)"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$REPO_ROOT" || exit 2 # #14249
cd "$REPO_ROOT"

CRATE_DIR="${OKF_CRATE_DIR:-crates/trusty-okf}"
SRC="$CRATE_DIR/src"
STATUS=0
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

nl='
'
# fail <check-name> <newline-separated findings>
fail() { echo "FAIL $1"; printf '%s\n' "$2" | sed 's/^/     /'; STATUS=1; }

if [ ! -d "$SRC" ] || [ -z "$(find "$SRC" -name '*.rs' -type f | head -n 1)" ]; then
  echo "check_okf_boundary: no .rs file under $SRC; nothing to check is a failure" >&2
  exit 1
fi

# tree_of <fixture-var-value> <out> <cargo feature flag>: the crate names in
# trusty-okf's normal+dev+build graph across every target platform.
tree_of() {
  local fixture="$1" out="$2" flag="$3"
  if [ -n "$fixture" ]; then
    cp "$fixture" "$out.raw"
  else
    cargo tree -q --locked -p trusty-okf -e normal,dev,build --target all \
      "$flag" --prefix none --format '{p}' > "$out.raw"
  fi
  awk '{print $1}' "$out.raw" | sort -u > "$out"
  if [ "$(head -n 1 "$out.raw" | awk '{print $1}')" != "trusty-okf" ]; then
    echo "check_okf_boundary: dependency tree ($flag) does not start at trusty-okf" >&2
    exit 1
  fi
}
tree_of "${OKF_TREE_ALL:-}" "$TMP/all" --all-features
tree_of "${OKF_TREE_CORE:-}" "$TMP/core" --no-default-features

# banned_deps <check-name> <tree-file> <regex>: every crate name in the tree
# that matches the anchored extended regex is a finding.
banned_deps() {
  local name="$1" tree="$2" re="$3" hits
  hits="$(grep -E "^($re)\$" "$tree" || true)"
  if [ -n "$hits" ]; then
    fail "$name" "$(printf '%s\n' "$hits" | sed 's/^/banned dependency: /')"
  else
    echo "ok   $name"
  fi
}

# banned_src <check-name> <perl-regex>: every src/ line matching is a finding.
# #10746 H1: a scan that errors is a failure, never an empty result. perl -n
# exits 0 on no match, so any non-zero status or stderr output is an error.
banned_src() {
  local name="$1" re="$2" hits
  # #10746 S8: the CLI reads its arguments; `std::env::args_os()` in
  # src/main.rs is the one allowed `env` route (see the header).
  if ! hits="$(find "$SRC" -name '*.rs' -type f | sort |
    OKF_RE="$re" OKF_MAIN="$SRC/main.rs" xargs perl -ne 'my $l = $_;
      $l =~ s/\Qstd::env::args_os()\E//g if $ARGV eq $ENV{OKF_MAIN};
      print "$ARGV:$.: $_" if $l =~ /$ENV{OKF_RE}/; close ARGV if eof' \
      2> "$TMP/scan.err")" || [ -s "$TMP/scan.err" ]; then
    fail "$name" "source scan failed; the check cannot pass$nl$(cat "$TMP/scan.err")"
    return
  fi
  if [ -n "$hits" ]; then
    fail "$name" "$hits"
  else
    echo "ok   $name"
  fi
}

# B1: agent, MCP and connector crates. trusty-kb is the crate trusty-okf
# replaced (deleted in #10746 S11); its name stays banned so a crate of that
# name, with its MCP server and agent coupling, cannot come back as a dep.
# #10746 S13: trusty-connectors holds the import adapters and their Google
# credential; the edge runs trusty-connectors -> trusty-okf only.
banned_deps c11_no_agent_or_connector_deps "$TMP/all" \
  'trusty-assistants|trusty-agents|trusty-agents-common|trusty-agents-ui|trusty-mcp|trusty-mcp-services|trusty-gworkspace|trusty-channels|trusty-kb|tc-services|trusty-connectors'

# B3 (env/home), B4 (agent home layout), B5 (index lifecycle and names).
# #10746 H2: B3 bars deriving a path from an environment variable, so the bare
# token `env` is banned: every route to std::env::var/var_os (a brace import,
# `use std::{env as e}`, a multi-line group) and env!/option_env! spell it.
# #10746 H3: a string literal naming trusty-agents anywhere in it, matched
# from either quote so a literal split across lines is still caught.
# #11632: the crate's new name, trusty-assistants, is banned the same way.
banned_src c12_no_agent_paths_or_index_names \
  '\benv\b|knowledge_dir|TRUSTY_AGENTS_HOME|KB_KNOWLEDGE_DIR|home_dir|\.trusty-agents|"[^"]*trusty-agents|trusty-agents[^"]*"|\.trusty-assistants|"[^"]*trusty-assistants|trusty-assistants[^"]*"|\bokg\b|stores/|assistant-okg-|search\.index\.create|search\.index\.delete'

# B6: connector-specific Locator variants stay in trusty-assistants.
banned_src c13_no_connector_locator_variants '\bGmail\b|\bDrive\b'

# B6: no credential handling.
banned_deps b6_no_credential_deps "$TMP/all" \
  'oauth2|yup-oauth2|gcp_auth|keyring|security-framework|secret-service|trusty-secrets|google-[a-z0-9_-]+'

# B7: no MCP surface and no stdio server binary. #10746 S8: src/main.rs is
# the CLI (SPEC-OKF-01 §4.10); it is scanned like every other file below.
mcp_hits=""
if grep -qE '^\[\[bin\]\]' "$CRATE_DIR/Cargo.toml"; then
  mcp_hits="$CRATE_DIR/Cargo.toml declares a [[bin]] target$nl"
fi
[ -e "$SRC/bin" ] && mcp_hits="$mcp_hits$SRC/bin/ exists$nl"
if grep -qE '^(rmcp|trusty-mcp)$' "$TMP/all"; then
  mcp_hits="${mcp_hits}MCP framework crate in the dependency graph$nl"
fi
if [ -n "$mcp_hits" ]; then
  fail c14_no_mcp_surface "${mcp_hits%$nl}"
else
  banned_src c14_no_mcp_surface '"tools/list"|"tools/call"|inputSchema|--stdio|run_stdio_loop|"serve"'
fi

# B8: the core (no features) has no async runtime and no socket client.
banned_deps c15_core_network_free "$TMP/core" \
  'tokio|async-std|smol|async-io|async-net|mio|reqwest|hyper|hyper-util|ureq|isahc|surf|curl|socket2|h2|tonic|tungstenite|tokio-tungstenite'
if [ "${OKF_SKIP_BUILD:-0}" != 1 ]; then
  if cargo check -q --locked -p trusty-okf --no-default-features > "$TMP/build.log" 2>&1; then
    echo "ok   c15_core_builds_without_default_features"
  else
    echo "FAIL c15_core_builds_without_default_features"
    sed 's/^/     /' "$TMP/build.log"
    STATUS=1
  fi
fi

# B9: no extraction backend is ever linked, under any feature.
banned_deps b9_no_extraction_backend "$TMP/all" 'xberg|ort|ort-sys|candle-core'

# B2 inverse half (#10746 S11): trusty-assistants depends on trusty-okf. B1
# (c11 above) already bars the reverse edge.
if [ -n "${OKF_TREE_INV:-}" ]; then
  cp "$OKF_TREE_INV" "$TMP/inv.raw"
else
  cargo tree -q --locked --workspace -i trusty-okf -e normal \
    --prefix none --format '{p}' > "$TMP/inv.raw"
fi
# #10746 S13 fix round: one awk with no early-exit pipe. `awk | grep -q`
# under pipefail can return 141 (SIGPIPE) on a large tree, whatever grep found.
if awk '$1 == "trusty-assistants" { f = 1 } END { exit !f }' "$TMP/inv.raw"; then
  echo "ok   b2_trusty_assistants_depends_on_okf"
else
  fail b2_trusty_assistants_depends_on_okf "cargo tree -i trusty-okf lists no trusty-assistants"
fi

# #10746 S13: the connector crate holds the adapters' credentials, so the
# agent core never links it, under any feature or edge kind.
if [ -n "${OKF_TREE_AGENTS:-}" ]; then
  cp "$OKF_TREE_AGENTS" "$TMP/agents.raw"
else
  cargo tree -q --locked -p trusty-assistants -e normal,dev,build --target all \
    --all-features --prefix none --format '{p}' > "$TMP/agents.raw"
fi
if [ "$(head -n 1 "$TMP/agents.raw" | awk '{print $1}')" != "trusty-assistants" ]; then
  fail b11_agents_do_not_link_connectors "trusty-assistants' dependency tree does not start at trusty-assistants"
elif awk '$1 == "trusty-connectors" { f = 1 } END { exit !f }' "$TMP/agents.raw"; then
  fail b11_agents_do_not_link_connectors "trusty-assistants depends on trusty-connectors"
else
  echo "ok   b11_agents_do_not_link_connectors"
fi

echo "note: B10 (child-process environment) is the tests c139_adapter_gets_exactly_the_caller_environment (crates/trusty-okf/tests/adapter_criteria.rs) and c104_worker_env_is_the_allow_list_and_cwd_is_empty (crates/trusty-okf/tests/worker_criteria.rs)"
echo "note: criterion 13 registry.toml load is the test golden_registry_loads_every_row (crates/trusty-okf/tests/build_criteria.rs)"

if [ "$STATUS" -eq 0 ]; then
  echo "check_okf_boundary: OK"
else
  echo "check_okf_boundary: boundary breach (SPEC-OKF-01 §2.7.1)" >&2
fi
exit "$STATUS"
