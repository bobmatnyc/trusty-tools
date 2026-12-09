#!/usr/bin/env bash
#
# sandbox_code_daemon_selftest.sh — self-test for scripts/sandbox_code_daemon.sh
# (issues #6637, #9121).
#
# Why: the launcher's whole job is what it does NOT pass and what it will NOT
#   kill. A launcher that forwarded one inherited credential, or signalled a
#   pid it did not spawn, would look exactly like a working one.
# What: runs the launcher with a stub `--bin` (a shell script that records its
#   environment and argv and binds a Unix socket with python3; no real tcode
#   starts) from a caller environment polluted with fake secrets. Cases:
#     allowlist   a dry run and a stubbed run show only the pinned and
#                 forwarded names; the fake GITHUB_TOKEN, OPENROUTER_API_KEY
#                 and TELEGRAM_BOT_TOKEN never reach the stub or the output
#     argv        exactly `serve --project <dir>/project`; no --http, no --port
#     no-port     `--port` is refused as an unknown argument (#6637)
#     socket      the launcher reports the socket the stub bound at
#                 <dir>/data/trusty-code/trusty-code.sock
#     cwd         the child runs under <dir>/home; a --dir under an ancestor
#                 `.env.local` refuses
#     real-home   a --dir that resolves to the real home refuses
#     stop-owned  `--stop DIR` ends the recorded pid and removes sandbox.pid
#     stop-decoy  `--stop DIR` refuses a recorded pid whose argv lacks the
#                 project token and leaves that process alive
#     bin-fresh-*  (#10755) against a temp git source root (SANDBOX_SRC_ROOT)
#                 and a stubbed dependency tree (BIN_FRESH_SOURCES_CMD): a
#                 stale build artifact refuses and starts nothing, also via a
#                 symlink, a custom profile dir, or a newer dependency crate;
#                 a missing source refuses; a fresh one and --allow-stale
#                 pass; an installed-style stub passes with a notice
#                 the override is announced, and ignored with a warning
#                 unless BIN_FRESH_TEST=1
#     content-*   (#11793) a stubbed run installs a bundle packaged from the
#                 repo's content/ and a content-lock.toml that verifies (sha256,
#                 manifest first, tag); under --config-dir it lands there
#                 instead; a planted $HOME/.trusty-mpm/content is not
#                 copied; a copy of the launcher whose tree
#                 has no content/, or whose packaging fails, exits 1 naming the
#                 cause and starts nothing
#
# Usage: ./scripts/sandbox_code_daemon_selftest.sh
# Exit:  0 when every case behaves; 1 naming each case that does not.
# Portability: bash 3.2 (macOS) and bash 5 (Linux CI).

# #7812: re-exec under bash when started from zsh (the harness shell).
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LAUNCHER="$SCRIPT_DIR/sandbox_code_daemon.sh"
# /tmp, not $TMPDIR: the socket path must fit sun_path (macOS $TMPDIR is long).
WORK="$(mktemp -d /tmp/tcsb.XXXXXX)"
WORK="$(cd "$WORK" && pwd -P)"
DECOY=""
cleanup() {
  [ -z "$DECOY" ] || kill "$DECOY" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

FAILED=""
fail() {
  echo "FAIL: $1" >&2
  FAILED="$FAILED $1"
}
# fail_out NAME FILE: fail NAME and show the launcher output in FILE once.
fail_out() {
  fail "$1"
  sed 's/^/    | /' "$2" >&2
}

command -v python3 >/dev/null || { echo "sandbox_code_daemon_selftest: needs python3" >&2; exit 1; }
PY="$(command -v python3)"

# The stub: record env and argv, bind the socket the real daemon would, wait.
STUB="$WORK/bin/tcode"
mkdir -p "$WORK/bin"
cat > "$STUB" <<STUB_EOF
#!/bin/bash
env > "\$HOME/../stub.env"
printf '%s\n' "\$@" > "\$HOME/../stub.argv"
pwd -P > "\$HOME/../stub.cwd"
exec "$PY" -c 'import os, signal, socket, sys, time
p = os.path.join(os.environ["TRUSTY_DATA_DIR_OVERRIDE"], "trusty-code", "trusty-code.sock")
os.makedirs(os.path.dirname(p), exist_ok=True)
s = socket.socket(socket.AF_UNIX)
s.bind(p)
s.listen(1)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
while True:
    time.sleep(0.2)' "\$@"
STUB_EOF
chmod +x "$STUB"

export GITHUB_TOKEN=fake-gh OPENROUTER_API_KEY=fake-or TELEGRAM_BOT_TOKEN=fake-tg
export TCODE_MOCK_LLM=echo

# verify_content NAME CACHE: CACHE holds a content-lock.toml (only `tag` and
# `sha256`) whose sha256 is that of CACHE/<tag>.tar.gz, a bundle whose first
# entry is bundle-manifest.toml naming the same tag, and agents/BASE-AGENT.md
# (trusty-common content/lock.rs and bundle.rs).
verify_content() {
  local name="$1" cache="$2" why
  # shellcheck disable=SC2016  # a python program, not shell
  why="$("$PY" -I -c 'import hashlib, os, re, sys, tarfile
cache = sys.argv[1]
lock = os.path.join(cache, "content-lock.toml")
if not os.path.isfile(lock):
    sys.exit(f"no {lock}")
keys = {}
for line in open(lock, encoding="utf-8"):
    line = line.strip()
    if not line or line.startswith("#"):
        continue
    m = re.fullmatch(r"([a-z0-9_]+) = \"([^\"]*)\"", line)
    if not m:
        sys.exit(f"lock line not `key = \"value\"`: {line!r}")
    keys[m.group(1)] = m.group(2)
if set(keys) != {"tag", "sha256"}:
    sys.exit(f"lock keys {sorted(keys)}, want [sha256, tag]")
tag, want = keys["tag"], keys["sha256"]
if not re.fullmatch(r"content-v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?", tag):
    sys.exit(f"lock tag {tag!r} is not content-vX.Y.Z")
if not re.fullmatch(r"[0-9a-f]{64}", want):
    sys.exit(f"lock sha256 {want!r} is not 64 hex")
bundle = os.path.join(cache, f"{tag}.tar.gz")
got = hashlib.sha256(open(bundle, "rb").read()).hexdigest()
if got != want:
    sys.exit(f"{bundle} sha256 {got} != lock {want}")
with tarfile.open(bundle, "r:gz") as t:
    names = t.getnames()
    if not names or names[0] != "bundle-manifest.toml":
        sys.exit(f"first entry {names[:1]}, want bundle-manifest.toml")
    manifest = t.extractfile("bundle-manifest.toml").read().decode()
if f"tag = \"{tag}\"" not in manifest or "schema_major = 1" not in manifest:
    sys.exit("manifest does not name the lock tag and schema_major 1")
if "agents/BASE-AGENT.md" not in names:
    sys.exit("bundle has no agents/BASE-AGENT.md")' "$cache" 2>&1)" || fail "$name ($why)"
}

# run_bounded OUT ARGS...: run the launcher in the background for at most
# 15 s; a launcher still running then is stopped and reported as exit 124.
RB_RC=0
run_bounded() {
  local out="$1" pid i=0
  shift
  "$LAUNCHER" "$@" > "$out" 2>&1 &
  pid=$!
  while [ "$i" -lt 150 ] && kill -0 "$pid" 2>/dev/null; do sleep 0.1; i=$((i + 1)); done
  if kill -0 "$pid" 2>/dev/null; then
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    RB_RC=124
    return 0
  fi
  RB_RC=0
  wait "$pid" || RB_RC=$?
}

# start_stubbed OUT DIR ARGS...: start the launcher on the stub, set SS_PID and
# wait for its socket line; the caller stops it with --stop DIR.
SS_PID=""
start_stubbed() {
  local out="$1" dir="$2"
  shift 2
  "$LAUNCHER" --bin "$STUB" --dir "$dir" "$@" > "$out" 2>&1 &
  SS_PID=$!
  for _ in $(seq 1 100); do
    grep -q "serving socket\|refused" "$out" 2>/dev/null && break
    sleep 0.1
  done
}

# allowlist + argv (dry run)
D1="$WORK/d1"; mkdir -p "$D1"
out="$("$LAUNCHER" --bin "$STUB" --dir "$D1" --dry-run 2>&1)" || fail "dry-run exit"
case "$out" in *fake-gh*|*fake-or*|*fake-tg*|*GITHUB_TOKEN*|*OPENROUTER*|*TELEGRAM*) fail "allowlist (dry run leaks a secret name or value)" ;; esac
case "$out" in *"TRUSTY_SANDBOX=1"*) ;; *) fail "allowlist (TRUSTY_SANDBOX=1 missing)" ;; esac
case "$out" in *"TCODE_MOCK_LLM=echo"*) ;; *) fail "allowlist (TCODE_MOCK_LLM not forwarded)" ;; esac
case "$out" in *"argv: $STUB serve --project $D1/project"$'\n'*) ;; *) fail "argv (dry run)" ;; esac
case "$out" in *--http*|*--port*) fail "argv (dry run passes a TCP flag)" ;; esac

# no-port
rc=0; "$LAUNCHER" --bin "$STUB" --dir "$D1" --port 7882 --dry-run >/dev/null 2>&1 || rc=$?
[ "$rc" -eq 2 ] || fail "no-port (exit $rc, want 2)"

# socket + allowlist + cwd + stop-owned (stubbed run)
D2="$WORK/d2"; mkdir -p "$D2"
"$LAUNCHER" --bin "$STUB" --dir "$D2" > "$WORK/run.out" 2>&1 &
LPID=$!
for _ in $(seq 1 100); do
  grep -q "serving socket" "$WORK/run.out" 2>/dev/null && break
  sleep 0.1
done
grep -q "serving socket: $D2/data/trusty-code/trusty-code.sock" "$WORK/run.out" || fail "socket: $(cat "$WORK/run.out")"
if grep -qE 'GITHUB_TOKEN|OPENROUTER|TELEGRAM' "$D2/stub.env" 2>/dev/null; then fail "allowlist (stub received a secret)"; fi
grep -q '^TRUSTY_DATA_DIR_OVERRIDE='"$D2"'/data$' "$D2/stub.env" || fail "allowlist (data dir override missing)"
[ "$(cat "$D2/stub.cwd" 2>/dev/null)" = "$D2/home" ] || fail "cwd (child ran in $(cat "$D2/stub.cwd" 2>/dev/null))"
# #11793: the bundle and lock are in place under the default config dir.
verify_content content-lock "$D2/home/.trusty-mpm/content"
"$LAUNCHER" --stop "$D2" >/dev/null 2>&1 || fail "stop-owned (--stop failed)"
wait "$LPID" 2>/dev/null || true
[ ! -f "$D2/sandbox.pid" ] || fail "stop-owned (sandbox.pid kept)"

# cwd: an ancestor .env.local refuses
D3="$WORK/envtree/d3"; mkdir -p "$D3"; : > "$WORK/envtree/.env.local"
rc=0; "$LAUNCHER" --bin "$STUB" --dir "$D3" --dry-run >/dev/null 2>&1 || rc=$?
[ "$rc" -eq 1 ] || fail "cwd (.env.local ancestor: exit $rc, want 1)"

# real-home
case "$(uname -s)" in
  Darwin) RH="$(dscl . -read "/Users/$(id -un)" NFSHomeDirectory 2>/dev/null | sed -n 's/^NFSHomeDirectory: //p')" ;;
  *) RH="$(getent passwd "$(id -u)" 2>/dev/null | cut -d: -f6)" ;;
esac
if [ -n "$RH" ] && [ -d "$RH" ]; then
  rc=0; "$LAUNCHER" --bin "$STUB" --dir "$RH" --dry-run >/dev/null 2>&1 || rc=$?
  [ "$rc" -eq 1 ] || fail "real-home (exit $rc, want 1)"
fi

# stop-decoy: a recorded pid whose argv lacks the project token survives
D4="$WORK/d4"; mkdir -p "$D4"
sleep 60 &
DECOY=$!
echo "$DECOY" > "$D4/sandbox.pid"
printf '%s\n' "$D4/project" > "$D4/sandbox.project"
rc=0; "$LAUNCHER" --stop "$D4" >/dev/null 2>&1 || rc=$?
[ "$rc" -eq 1 ] || fail "stop-decoy (exit $rc, want 1)"
kill -0 "$DECOY" 2>/dev/null || fail "stop-decoy (decoy was signalled)"

# bin-fresh (#10755): a temp source root and a stubbed dependency tree
# (BIN_FRESH_SOURCES_CMD), so neither the real tree nor cargo changes the
# answer. Sources: trusty-code lib.rs 2020-06, trusty-newdep lib.rs 2020-08 (a
# dependency no fixed list names, as a newly added crate would be). Stubs: debug/tcode, profiling/tcode, tcode-mark 2020-01
# (stale), debug/tcode-mid 2020-07, release/tcode now (fresh).
SRC="$WORK/src"
TGT="$WORK/tgt"
mkdir -p "$SRC/crates/trusty-code/src" "$SRC/crates/trusty-newdep/src" \
  "$TGT/debug" "$TGT/release" "$TGT/profiling"
echo "pub fn f() {}" > "$SRC/crates/trusty-code/src/lib.rs"
echo "pub fn g() {}" > "$SRC/crates/trusty-newdep/src/lib.rs"
touch -d 2020-06-01T00:00:00 "$SRC/crates/trusty-code/src/lib.rs"
touch -d 2020-08-01T00:00:00 "$SRC/crates/trusty-newdep/src/lib.rs"
git -C "$SRC" init -q
git -C "$SRC" add crates
: > "$TGT/.rustc_info.json"
for b in debug/tcode profiling/tcode debug/tcode-mid release/tcode; do cp "$STUB" "$TGT/$b"; done
# Exits at once, so a launcher that wrongly starts it fails instead of hanging.
printf "#!/bin/sh\n: > \"\$HOME/../stub-ran\"\n" > "$TGT/debug/tcode-mark"
chmod +x "$TGT/debug/tcode-mark"
touch -d 2020-01-01T00:00:00 "$TGT/debug/tcode" "$TGT/profiling/tcode" "$TGT/debug/tcode-mark"
touch -d 2020-07-01T00:00:00 "$TGT/debug/tcode-mid"
ln -s "$TGT/debug/tcode" "$WORK/link-tcode"
# The stubbed `cargo tree` output; it runs in the source root.
TREE="$WORK/tree-tc"
# shellcheck disable=SC2016  # $(pwd -P) expands in the stub, not here
printf '%s\n' '#!/bin/sh' 'echo "trusty-code v0.0.0 ($(pwd -P)/crates/trusty-code)"' > "$TREE"
# shellcheck disable=SC2016  # $(pwd -P) expands in the stub, not here
printf '%s\n' '#!/bin/sh' 'echo "trusty-code v0.0.0 ($(pwd -P)/crates/trusty-code)"' \
  'echo "trusty-newdep v0.0.0 ($(pwd -P)/crates/trusty-newdep)"' > "$TREE-deps"
chmod +x "$TREE" "$TREE-deps"
D5="$WORK/d5"; mkdir -p "$D5"
# fresh_case NAME WANT_RC NEEDLE TREE_CMD SRC_ROOT LAUNCHER_ARGS...
fresh_case() {
  local name="$1" want="$2" needle="$3" tree="$4" root="$5" rc=0 out
  shift 5
  out="$(SANDBOX_SRC_ROOT="$root" BIN_FRESH_TEST=1 BIN_FRESH_SOURCES_CMD="$tree" "$LAUNCHER" "$@" 2>&1)" || rc=$?
  [ "$rc" -eq "$want" ] || fail "$name (exit $rc, want $want)"
  case "$out" in *"$needle"*) ;; *) fail "$name (output lacks '$needle'): $out" ;; esac
}
fresh_case bin-fresh-stale-dry-run 1 "is older than its newest source $SRC/crates/trusty-code/src/lib.rs" \
  "$TREE" "$SRC" --bin "$TGT/debug/tcode" --dir "$D5" --dry-run
fresh_case bin-fresh-stale 1 "refused: stale build artifact $TGT/debug/tcode-mark" \
  "$TREE" "$SRC" --bin "$TGT/debug/tcode-mark" --dir "$D5"
[ ! -e "$D5/home" ] && [ ! -e "$D5/stub-ran" ] || fail "bin-fresh-stale (the launcher started or created something)"
fresh_case bin-fresh-symlink 1 "refused: stale build artifact $TGT/debug/tcode" \
  "$TREE" "$SRC" --bin "$WORK/link-tcode" --dir "$D5" --dry-run
fresh_case bin-fresh-profile 1 "refused: stale build artifact $TGT/profiling/tcode" \
  "$TREE" "$SRC" --bin "$TGT/profiling/tcode" --dir "$D5" --dry-run
fresh_case bin-fresh-dependency 1 "is older than its newest source $SRC/crates/trusty-newdep/src/lib.rs" \
  "$TREE-deps" "$SRC" --bin "$TGT/debug/tcode-mid" --dir "$D5" --dry-run
fresh_case bin-fresh-fresh 0 "fresh: build artifact" \
  "$TREE-deps" "$SRC" --bin "$TGT/release/tcode" --dir "$D5" --dry-run
fresh_case bin-fresh-allow-stale 0 "warning: --allow-stale" \
  "$TREE" "$SRC" --bin "$TGT/debug/tcode" --dir "$D5" --dry-run --allow-stale
fresh_case bin-fresh-installed 0 "notice: installed binary (not under a cargo target dir)" \
  "$TREE" "$SRC" --bin "$STUB" --dir "$D5" --dry-run
fresh_case bin-fresh-override-notice 0 "sources from BIN_FRESH_SOURCES_CMD override: $TREE" \
  "$TREE" "$SRC" --bin "$TGT/debug/tcode-mid" --dir "$D5" --dry-run
# Without BIN_FRESH_TEST the stub (which marks tcode-mid fresh) is ignored
# with a warning, and the real derivation refuses (cargo cannot read $SRC).
rc=0; out="$(SANDBOX_SRC_ROOT="$SRC" BIN_FRESH_SOURCES_CMD="$TREE" "$LAUNCHER" --bin "$TGT/debug/tcode-mid" --dir "$D5" --dry-run 2>&1)" || rc=$?
[ "$rc" -eq 1 ] || fail "bin-fresh-override-ignored (exit $rc, want 1)"
case "$out" in *"warning: BIN_FRESH_SOURCES_CMD is set but ignored"*) ;; *) fail "bin-fresh-override-ignored (no warning): $out" ;; esac
rc=0; out="$(SANDBOX_SRC_ROOT="$SRC" BIN_FRESH_SOURCES_CMD="$TREE" "$LAUNCHER" --bin "$TGT/debug/tcode" --dir "$D5" --dry-run 2>&1)" || rc=$?
[ "$rc" -eq 1 ] || fail "bin-fresh-override-ignored-stale (exit $rc, want 1)"
case "$out" in *"refused: cannot judge the freshness of $TGT/debug/tcode"*) ;; *) fail "bin-fresh-override-ignored-stale (no refusal): $out" ;; esac
mkdir -p "$WORK/not-a-repo"
fresh_case bin-fresh-no-source 1 "no source file of trusty-code found by git" \
  "$TREE" "$WORK/not-a-repo" --bin "$TGT/release/tcode" --dir "$D5" --dry-run

# content-config-dir (#11793): --config-dir moves the bundle with the config dir.
D6="$WORK/d6"; mkdir -p "$D6"
start_stubbed "$WORK/run6.out" "$D6" --config-dir "$D6/cfg"
grep -q "serving socket" "$WORK/run6.out" || fail_out "content-config-dir (no socket)" "$WORK/run6.out"
verify_content content-config-dir "$D6/cfg/.trusty-mpm/content"
[ ! -e "$D6/home/.trusty-mpm/content" ] || fail "content-config-dir (bundle also under <dir>/home)"
"$LAUNCHER" --stop "$D6" >/dev/null 2>&1 || fail "content-config-dir (--stop failed)"
wait "$SS_PID" 2>/dev/null || true

# content-real-home (#11793): a planted, readable $HOME/.trusty-mpm/content is
# not copied: its marker and tag reach nothing under <dir> or the output.
FH="$WORK/fakehome/.trusty-mpm/content"; mkdir -p "$FH"
printf 'tag = "content-v1.2.3"\nsha256 = "%s"\n' "$(printf 'f%.0s' $(seq 1 64))" > "$FH/content-lock.toml"
echo "REALHOME-MARKER" > "$FH/content-v1.2.3.tar.gz"
D7="$WORK/d7"; mkdir -p "$D7"
HOME="$WORK/fakehome" start_stubbed "$WORK/run7.out" "$D7"
grep -q "serving socket" "$WORK/run7.out" || fail_out "content-real-home (no socket)" "$WORK/run7.out"
verify_content content-real-home "$D7/home/.trusty-mpm/content"
if grep -rqE 'REALHOME-MARKER|content-v1\.2\.3' "$D7" "$WORK/run7.out" 2>/dev/null; then
  fail "content-real-home (the planted real-home content reached the sandbox)"
fi
"$LAUNCHER" --stop "$D7" >/dev/null 2>&1 || fail "content-real-home (--stop failed)"
wait "$SS_PID" 2>/dev/null || true
[ "$(cat "$FH/content-v1.2.3.tar.gz")" = "REALHOME-MARKER" ] || fail "content-real-home (planted bundle changed)"

# content-missing / content-pack-fail (#11793): a copy of the launcher in a
# tree with no content/, or with content/ the packer refuses, exits 1 naming
# the cause and starts nothing.
for t in norepo badrepo; do
  mkdir -p "$WORK/$t/scripts"
  cp "$LAUNCHER" "$SCRIPT_DIR/package_content.sh" "$WORK/$t/scripts/"
  cp -R "$SCRIPT_DIR/lib" "$WORK/$t/scripts/lib"
done
mkdir -p "$WORK/badrepo/content/agents" "$WORK/badrepo/content/skills"
echo "# agent" > "$WORK/badrepo/content/agents/BASE-AGENT.md"
LAUNCHER_REAL="$LAUNCHER"
LAUNCHER="$WORK/norepo/scripts/sandbox_code_daemon.sh"
D8="$WORK/d8"; mkdir -p "$D8"
run_bounded "$WORK/run8.out" --bin "$STUB" --dir "$D8"
[ "$RB_RC" -eq 1 ] || fail_out "content-missing (exit $RB_RC, want 1)" "$WORK/run8.out"
grep -q "refused: no content tree at $WORK/norepo/content" "$WORK/run8.out" || fail_out "content-missing (cause not named)" "$WORK/run8.out"
[ ! -e "$D8/stub.env" ] || fail "content-missing (the daemon started)"
LAUNCHER="$WORK/badrepo/scripts/sandbox_code_daemon.sh"
D9="$WORK/d9"; mkdir -p "$D9"
run_bounded "$WORK/run9.out" --bin "$STUB" --dir "$D9"
[ "$RB_RC" -eq 1 ] || fail_out "content-pack-fail (exit $RB_RC, want 1)" "$WORK/run9.out"
grep -q "refused: packaging $WORK/badrepo/content failed" "$WORK/run9.out" || fail_out "content-pack-fail (cause not named)" "$WORK/run9.out"
grep -q "package_content: source directory for 'skills' holds no files" "$WORK/run9.out" || fail_out "content-pack-fail (packer error not shown)" "$WORK/run9.out"
[ ! -e "$D9/stub.env" ] || fail "content-pack-fail (the daemon started)"
[ ! -e "$D9/home/.trusty-mpm/content/content-lock.toml" ] || fail "content-pack-fail (a lock was written)"
LAUNCHER="$LAUNCHER_REAL"

if [ -n "$FAILED" ]; then
  echo "sandbox_code_daemon_selftest: FAILED:$FAILED" >&2
  exit 1
fi
echo "sandbox_code_daemon_selftest: OK"
