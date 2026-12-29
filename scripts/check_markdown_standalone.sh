#!/usr/bin/env bash
#
# check_markdown_standalone.sh — trusty-markdown from a clean cargo install,
# with no environment setup (#13967).
#
# Why: `cargo install --locked trusty-markdown trusty-summarizer-convert` must
#   give a CLI, an MCP server and a library that convert PDF, DOCX, PPTX and
#   CSV with TRUSTY_SUMMARIZER_CONVERT unset and nothing else on PATH; with
#   only trusty-markdown installed, a worker format must fail with an error
#   that names the worker's install command.
# What: with a fresh CARGO_HOME and target dirs under one work dir, runs
#   `cargo install --locked --path` (the registry install, simulated until the
#   crates are published) of trusty-markdown into two roots, `full` and
#   `bare`, and of the worker into `full` only, then builds the library
#   example `convert`. Every check then runs under `env -i` with a fresh HOME
#   and PATH=<root>/bin plus the system directories:
#     full: the CLI, one `trusty-markdown mcp` JSON-RPC session and the
#           example convert each PDF, DOCX, PPTX and CSV in the fixture dir;
#           the example must report the worker in full/bin; an XLSX, if
#           present, must be refused citing RUSTSEC-2026-0436.
#     bare: the CLI, the MCP session and the example fail the PDF with
#           `worker_missing` naming `cargo install --locked
#           trusty-summarizer-convert`; the CLI still converts the CSV.
#   Before the runs it checks that no other PATH directory holds a worker.
#   Starts no container; on the Linux build host run it the same way.
# Usage: scripts/check_markdown_standalone.sh [FIXTURE_DIR]
#   FIXTURE_DIR: holds at least one .pdf, .docx, .pptx and .csv (names
#     without spaces or quotes); default the worker's test fixtures, with a
#     generated Shift_JIS CSV added. Every such file is checked.
#   CARGO: the cargo command, word-split (default `cargo`), for example
#     `rustup run 1.98.1 cargo` where a tool manager overrides the toolchain.
#   WORK: the work dir (default a new /tmp/trusty-markdown-standalone.XXXXXX).
#     It is kept, so a rerun with the same WORK reuses the builds.
#   CARGO_BUILD_JOBS is passed through to the builds.
# Exit: 0 when every check passes; 1 on any failed check; 2 on a setup or
#   build failure.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$REPO" || exit 2 # #14249
read -r -a CARGO_CMD <<<"${CARGO:-cargo}"
WORK="${WORK:-$(mktemp -d /tmp/trusty-markdown-standalone.XXXXXX)}"
mkdir -p "$WORK"
WORK="$(cd "$WORK" && pwd -P)"
SYS_PATH="/usr/bin:/bin:/usr/sbin:/sbin"
WORKER=trusty-summarizer-convert
INSTALL_CMD="cargo install --locked $WORKER"
FAILED=0

die() { echo "SETUP FAIL: $*" >&2; exit 2; }
pass() { echo "PASS  $*"; }
fail() { echo "FAIL  $*"; FAILED=1; }

# ---- fixtures -------------------------------------------------------------
if [ $# -ge 1 ]; then
  FIX="$(cd "$1" && pwd -P)" || die "no fixture dir $1"
else
  FIX="$WORK/fixtures"
  mkdir -p "$FIX"
  cp "$REPO"/workers/summarizer-convert/tests/fixtures/survey.{pdf,docx,pptx,xlsx} "$FIX/"
  # 名前,年齢 / 佐藤,30 / 髙橋,35 in Shift_JIS (CP932).
  printf '\x96\xbc\x91\x4f,\x94\x4e\x97\xee\r\n\x8d\xb2\x93\xa1,30\r\n\xee\xe0\x8b\xb4,35\r\n' \
    >"$FIX/sjis.csv"
fi
FILES=()
for ext in pdf docx pptx csv; do
  found=0
  for f in "$FIX"/*."$ext"; do
    [ -f "$f" ] || continue
    case "$(basename "$f")" in *[[:space:]\"\\]*) die "fixture name not plain: $f" ;; esac
    FILES+=("$f"); found=1
  done
  [ "$found" = 1 ] || die "no .$ext in $FIX"
done
PDF="$(ls "$FIX"/*.pdf | head -n 1)"
CSV="$(ls "$FIX"/*.csv | head -n 1)"
XLSX="$(ls "$FIX"/*.xlsx 2>/dev/null | head -n 1 || true)"

# ---- builds (one at a time, fresh CARGO_HOME) ----------------------------
export CARGO_HOME="$WORK/cargo-home"
mkdir -p "$CARGO_HOME" "$WORK/home"
build() {
  local log="$WORK/build-$1.log"; shift
  echo "build: $* (log $log)"
  "$@" >"$log" 2>&1 || { tail -n 30 "$log"; die "build failed: $*"; }
}
cd "$REPO"
for root in full bare; do
  build "markdown-$root" env CARGO_TARGET_DIR="$WORK/target" "${CARGO_CMD[@]}" \
    install --locked --force --path crates/trusty-markdown --root "$WORK/$root"
done
build worker env CARGO_TARGET_DIR="$WORK/target-worker" "${CARGO_CMD[@]}" \
  install --locked --force --path workers/summarizer-convert --root "$WORK/full"
build example env CARGO_TARGET_DIR="$WORK/target" "${CARGO_CMD[@]}" \
  build --locked --release -p trusty-markdown --example convert
EXAMPLE="$WORK/target/release/examples/convert"
[ -x "$EXAMPLE" ] || die "no example binary at $EXAMPLE"
cd "$WORK"

# ---- scrubbed runs --------------------------------------------------------
# run <root> <cmd...>: env -i with only HOME and PATH.
run() {
  local root="$1"; shift
  env -i HOME="$WORK/home" PATH="$WORK/$root/bin:$SYS_PATH" "$@"
}

# The PATH in each run must hold a worker in full/bin only.
for root in full bare; do
  IFS=: read -r -a dirs <<<"$WORK/$root/bin:$SYS_PATH"
  for d in "${dirs[@]}"; do
    if [ -e "$d/$WORKER" ] && [ "$d" != "$WORK/full/bin" ]; then
      die "a worker outside full/bin is on the run PATH: $d/$WORKER"
    fi
  done
done
[ -x "$WORK/full/bin/$WORKER" ] || die "worker not installed in full/bin"
[ ! -e "$WORK/bare/bin/$WORKER" ] || die "bare/bin holds a worker"
echo "env: env -i HOME=$WORK/home PATH=<root>/bin:$SYS_PATH (TRUSTY_SUMMARIZER_CONVERT unset)"
echo "full/bin: $(ls "$WORK/full/bin" | tr '\n' ' ')"
echo "bare/bin: $(ls "$WORK/bare/bin" | tr '\n' ' ')"
echo "fixtures: $FIX"

# summary <file>: byte count and the first non-blank line, cut to 70 chars.
summary() { printf '%s bytes; first line: %s' "$(wc -c <"$1" | tr -d ' ')" \
  "$(grep -m 1 -v '^[[:space:]]*$' "$1" | cut -c 1-70)"; }

# mcp_session <root>: one `trusty-markdown mcp` session asking initialize and
# one tools/call per path in MCP_PATHS; answers in $WORK/mcp-<root>.out.
mcp_session() {
  local root="$1" req="$WORK/mcp-$1.in" id=1
  echo '{"jsonrpc":"2.0","id":0,"method":"initialize","params":{}}' >"$req"
  for f in "${MCP_PATHS[@]}"; do
    printf '{"jsonrpc":"2.0","id":%d,"method":"tools/call","params":{"name":"convert_to_markdown","arguments":{"path":"%s"}}}\n' \
      "$id" "$(basename "$f")" >>"$req"
    id=$((id + 1))
  done
  run "$root" trusty-markdown mcp --root "$FIX" <"$req" >"$WORK/mcp-$root.out" 2>"$WORK/mcp-$root.err"
}

# answer <root> <id>: the answer line for request id.
answer() { grep -E "\"id\":$2[,}]" "$WORK/mcp-$1.out" || true; }

echo "== full: trusty-markdown and $WORKER installed"
for f in "${FILES[@]}"; do
  out="$WORK/cli-$(basename "$f").md"
  if run full trusty-markdown "$f" >"$out" 2>"$out.err" && [ -s "$out" ]; then
    pass "cli $(basename "$f"): $(summary "$out")"
  else
    fail "cli $(basename "$f"): $(cat "$out.err")"
  fi
done
if [ -n "$XLSX" ]; then
  if run full trusty-markdown "$XLSX" >/dev/null 2>"$WORK/xlsx.err"; then
    fail "cli $(basename "$XLSX"): converted; XLSX must stay off"
  elif grep -q 'RUSTSEC-2026-0436' "$WORK/xlsx.err"; then
    pass "cli $(basename "$XLSX") refused: $(cut -c 1-110 "$WORK/xlsx.err")"
  else
    fail "cli $(basename "$XLSX"): $(cat "$WORK/xlsx.err")"
  fi
fi

MCP_PATHS=("${FILES[@]}")
if mcp_session full; then
  id=1
  for f in "${MCP_PATHS[@]}"; do
    a="$(answer full "$id")"
    if [[ "$a" == *'"isError":false'* ]] && [[ "$a" != *'"text":""'* ]]; then
      pass "mcp $(basename "$f"): answer ${#a} bytes, isError false"
    else
      fail "mcp $(basename "$f"): ${a:-no answer} $(cat "$WORK/mcp-full.err")"
    fi
    id=$((id + 1))
  done
else
  fail "mcp session exited non-zero: $(cat "$WORK/mcp-full.err")"
fi

if run full "$EXAMPLE" "${FILES[@]}" >"$WORK/lib-full.md" 2>"$WORK/lib-full.err"; then
  n="$(grep -c '^== ' "$WORK/lib-full.md")"
  if grep -qx "convert example: worker $WORK/full/bin/$WORKER" "$WORK/lib-full.err" \
    && [ "$n" = "${#FILES[@]}" ]; then
    pass "library: $n files converted; $(head -n 1 "$WORK/lib-full.err")"
  else
    fail "library: $n of ${#FILES[@]} files; $(cat "$WORK/lib-full.err")"
  fi
else
  fail "library: $(cat "$WORK/lib-full.err")"
fi

echo "== bare: trusty-markdown only"
if run bare trusty-markdown "$PDF" >/dev/null 2>"$WORK/bare-cli.err"; then
  fail "cli $(basename "$PDF") converted with no worker"
elif grep -q "worker_missing: .*\`$INSTALL_CMD\`" "$WORK/bare-cli.err"; then
  pass "cli $(basename "$PDF") refused: $(cat "$WORK/bare-cli.err")"
else
  fail "cli $(basename "$PDF"): $(cat "$WORK/bare-cli.err")"
fi
if run bare trusty-markdown "$CSV" >"$WORK/bare-csv.md" 2>&1 && [ -s "$WORK/bare-csv.md" ]; then
  pass "cli $(basename "$CSV") still converts: $(summary "$WORK/bare-csv.md")"
else
  fail "cli $(basename "$CSV"): $(cat "$WORK/bare-csv.md")"
fi
MCP_PATHS=("$PDF")
mcp_session bare || true
a="$(answer bare 1)"
if [[ "$a" == *'"isError":true'* ]] && [[ "$a" == *"worker_missing: "*"$INSTALL_CMD"* ]]; then
  pass "mcp $(basename "$PDF") refused: isError true, names \`$INSTALL_CMD\`"
else
  fail "mcp $(basename "$PDF"): ${a:-no answer} $(cat "$WORK/mcp-bare.err")"
fi
if run bare "$EXAMPLE" "$PDF" >/dev/null 2>"$WORK/lib-bare.err"; then
  fail "library converted $(basename "$PDF") with no worker"
elif grep -q "worker_missing: .*$INSTALL_CMD" "$WORK/lib-bare.err"; then
  pass "library $(basename "$PDF") refused: worker_missing names \`$INSTALL_CMD\`"
else
  fail "library: $(cat "$WORK/lib-bare.err")"
fi

if [ "$FAILED" = 0 ]; then
  echo "RESULT: PASS (work dir $WORK)"
else
  echo "RESULT: FAIL (work dir $WORK)"
fi
exit "$FAILED"
