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
#     default-path (#12707) with no opt-in the daemon PATH is /usr/bin:/bin
#                 and no tm resolves on it
#     provider-key* (#12707) `--provider-key KEY` reads OPENROUTER_API_KEY
#                 through a stub `tm secrets exec` (a fake value, never a real
#                 secret); the value reaches the daemon only, never an argv,
#                 the output or a file; an unknown key or a locked vault exits
#                 1 and starts nothing; a malformed or connector name, or no
#                 tm, refuses; a dry run reads no vault
#     provider-key-stop-noterm (#12707) under --provider-key a daemon that
#                 ignores TERM is gone after `--stop`, and so is the stub tm:
#                 no pid that held the fake key survives
#     tm-bin*     (#12707) TM_BIN puts <dir>/bin/tm on the daemon PATH; a
#                 missing or non-executable TM_BIN refuses
#     with-memory* (#12707 G2) a stub trusty-memory (a test-owned process
#                 serving palace_info on its socket): with no flag the daemon
#                 keeps the unserved memory socket and no <dir>/memory is made;
#                 --with-memory points TRUSTY_MEMORY_SOCKET at a live socket
#                 under <dir>/memory that answers palace_info, gives the memory
#                 no caller secret, and --stop ends both; after a KILLed
#                 launcher --stop still ends both; a daemon that dies at start
#                 takes the memory with it; a memory that dies at start refuses
#                 before the daemon starts; a foreign recorded memory pid and a
#                 symlinked <dir>/memory refuse, and a lookalike decoy outside
#                 the sandbox is never signalled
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
ORPHAN=""
cleanup() {
  [ -z "$DECOY" ] || kill "$DECOY" 2>/dev/null || true
  # A failing provider-key-stop-noterm leaves its daemon; it ignores TERM.
  [ -z "$ORPHAN" ] || kill -KILL "$ORPHAN" 2>/dev/null || true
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
command -v tm > "\$HOME/../stub.tm" 2>/dev/null || :
echo "\$\$" > "\$HOME/../stub.pid"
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
# #12707: the same stub, but it ignores TERM (provider-key-stop-noterm).
STUB_NOTERM="$WORK/bin/tcode-noterm"
sed 's/lambda \*_: sys.exit(0)/signal.SIG_IGN/' "$STUB" > "$STUB_NOTERM"
chmod +x "$STUB_NOTERM"
grep -q 'SIGTERM, signal.SIG_IGN' "$STUB_NOTERM" || { echo "sandbox_code_daemon_selftest: cannot build the TERM-ignoring stub" >&2; exit 1; }

export GITHUB_TOKEN=fake-gh OPENROUTER_API_KEY=fake-or TELEGRAM_BOT_TOKEN=fake-tg
export TCODE_MOCK_LLM=echo
# #12707: an ambient tm choice must not change the default cases.
unset TM_BIN SANDBOX_TM_BIN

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
OUT1="$out"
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

# --- default-path / provider-key-* / tm-bin-* (#12707) --------------------
# default-path: with neither opt-in the daemon PATH is exactly /usr/bin:/bin
# and no tm resolves on it (D2's stubbed run above).
grep -qx 'PATH=/usr/bin:/bin' "$D2/stub.env" || fail "default-path (daemon PATH is not /usr/bin:/bin)"
[ ! -s "$D2/stub.tm" ] || fail "default-path (tm resolved on the daemon PATH: $(cat "$D2/stub.tm"))"
case "$OUT1" in *"PATH=/usr/bin:/bin"$'\n'*) ;; *) fail "default-path (dry run PATH)" ;; esac
case "$OUT1" in *"tm: "*) fail "default-path (dry run names a tm)" ;; esac

# A stub vault: `tm secrets exec --env NAME=KEY -- CMD...` as the real one
# does. It logs its argv, refuses key `missing-key` (unknown) and `locked-key`
# (locked vault) with exit 1, else sets NAME to a fake value and runs CMD.
# Like real tm (crates/trusty-mpm/src/bin/tm/commands/secrets/exec.rs) it
# forks CMD into its own process group, forwards TERM, INT and HUP to that
# group and exits with CMD's status. Real tm also KILLs the group 5 s after a
# signal; the stub does not, standing in for a tm that stalls past it.
# The fake value is no real credential.
FAKE_KEY=sk-or-stubfake
VAULT="$WORK/vault"
mkdir -p "$VAULT"
cat > "$VAULT/tm" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$@" > "${0%/*}/tm.argv"
[ "$1 $2 $3" = "secrets exec --env" ] || { echo "stub tm: unexpected argv" >&2; exit 64; }
spec="$4"
[ "$5" = "--" ] || exit 64
shift 5
case "${spec#*=}" in
  missing-key) echo "tm secrets exec: key missing-key does not resolve; nothing run" >&2; exit 1 ;;
  locked-key) echo "tm secrets exec: the vault is locked; nothing run" >&2; exit 1 ;;
esac
export "${spec%%=*}=sk-or-stubfake"
# Job control: the background job gets its own process group, as
# process_group(0) gives real tm's child.
set -m
"$@" &
child=$!
for sig in TERM INT HUP; do
  # shellcheck disable=SC2064  # bind sig and child now
  trap "kill -$sig -- -$child 2>/dev/null || :" "$sig"
done
rc=0
while :; do
  wait "$child" && rc=0 || rc=$?
  kill -0 "$child" 2>/dev/null || break
done
exit "$rc"
STUB
chmod +x "$VAULT/tm"

# provider-key-dry-run: names the key and the reference, reads no vault.
D10="$WORK/d10"; mkdir -p "$D10"
rc=0; out10="$(PATH="$VAULT:$PATH" "$LAUNCHER" --bin "$STUB" --dir "$D10" --provider-key or-key --dry-run 2>&1)" || rc=$?
[ "$rc" -eq 0 ] || fail "provider-key-dry-run (exit $rc): $out10"
case "$out10" in *"OPENROUTER_API_KEY=<from vault key or-key at launch; value not printed>"*) ;; *) fail "provider-key-dry-run (no key line): $out10" ;; esac
case "$out10" in *fake-or*|*"$FAKE_KEY"*) fail "provider-key-dry-run (a value was printed)" ;; esac
[ ! -e "$VAULT/tm.argv" ] || fail "provider-key-dry-run (the dry run read the vault)"

# provider-key: the stubbed daemon gets OPENROUTER_API_KEY from the vault stub
# (not the caller's exported fake-or); the value is in no argv, output or file.
D11="$WORK/d11"; mkdir -p "$D11"
PATH="$VAULT:$PATH" start_stubbed "$WORK/run11.out" "$D11" --provider-key or-key
grep -q "serving socket" "$WORK/run11.out" || fail_out "provider-key (no socket)" "$WORK/run11.out"
# The default run's names (D2, which forwards whatever of the allowlist the
# caller exported) plus OPENROUTER_API_KEY, and nothing else.
want="$({ sed 's/=.*//' "$D2/stub.env"; echo OPENROUTER_API_KEY; } | grep -vxE 'PWD|SHLVL|_|OLDPWD' | sort | tr '\n' ' ' || true)"
names="$(sed 's/=.*//' "$D11/stub.env" 2>/dev/null | grep -vxE 'PWD|SHLVL|_|OLDPWD' | sort | tr '\n' ' ' || true)"
[ "$names" = "$want" ] || fail "provider-key (stub saw [$names], want [$want])"
grep -qx "OPENROUTER_API_KEY=$FAKE_KEY" "$D11/stub.env" 2>/dev/null || fail "provider-key (the vault value did not reach the daemon)"
grep -qE 'fake-gh|fake-or|fake-tg' "$D11/stub.env" 2>/dev/null && fail "provider-key (a caller secret reached the daemon)"
grep -qx 'OPENROUTER_API_KEY=or-key' "$VAULT/tm.argv" 2>/dev/null || fail "provider-key (tm got [$(tr '\n' ' ' < "$VAULT/tm.argv" 2>/dev/null)])"
grep -q "$FAKE_KEY" "$VAULT/tm.argv" "$D11/stub.argv" "$WORK/run11.out" 2>/dev/null && fail "provider-key (the value reached an argv or the output)"
grep -rq "$FAKE_KEY" "$D11" --exclude=stub.env 2>/dev/null && fail "provider-key (the value was written to a file under the sandbox)"
grep -q 'OPENROUTER_API_KEY=<from vault key or-key at launch; value not printed>' "$WORK/run11.out" || fail_out "provider-key (no key line)" "$WORK/run11.out"
"$LAUNCHER" --stop "$D11" >/dev/null 2>&1 || fail "provider-key (--stop failed)"
wait "$SS_PID" 2>/dev/null || true
[ ! -f "$D11/sandbox.pid" ] || fail "provider-key (sandbox.pid kept)"

# provider-key-stop-noterm: tm's child ignores TERM. `--stop` must still leave
# neither the daemon nor tm alive; both are checked by pid.
D15="$WORK/d15"; mkdir -p "$D15"
PATH="$VAULT:$PATH" start_stubbed "$WORK/run15.out" "$D15" --provider-key or-key --bin "$STUB_NOTERM"
grep -q "serving socket" "$WORK/run15.out" || fail_out "provider-key-stop-noterm (no socket)" "$WORK/run15.out"
tm15="$(cat "$D15/sandbox.pid" 2>/dev/null || true)"
ORPHAN="$(cat "$D15/stub.pid" 2>/dev/null || true)"
if [ -z "$tm15" ] || [ -z "$ORPHAN" ] || [ "$tm15" = "$ORPHAN" ]; then
  fail "provider-key-stop-noterm (tm pid [$tm15], daemon pid [$ORPHAN]: the stub tm did not fork)"
fi
grep -qx "OPENROUTER_API_KEY=$FAKE_KEY" "$D15/stub.env" 2>/dev/null || fail "provider-key-stop-noterm (the daemon did not hold the fake key)"
"$LAUNCHER" --stop "$D15" > "$WORK/stop15.out" 2>&1 || fail_out "provider-key-stop-noterm (--stop failed)" "$WORK/stop15.out"
wait "$SS_PID" 2>/dev/null || true
for p in $tm15 $ORPHAN; do
  # A dead pid answers kill -0 with ESRCH; a zombie (unreaped) holds no env.
  st="$(ps -p "$p" -o stat= 2>/dev/null || true)"
  case "$st" in ''|Z*) ;; *) fail "provider-key-stop-noterm (pid $p, which held the fake key, is alive: $st)" ;; esac
done
[ ! -f "$D15/sandbox.pid" ] || fail "provider-key-stop-noterm (sandbox.pid kept)"

# provider-key-refused: an unknown key or a locked vault exits 1 with tm's
# message, starts no daemon and prints no value; a malformed or connector
# name, or no tm for the vault, refuses before anything runs.
for k in missing-key locked-key; do
  D12="$WORK/d12-$k"; mkdir -p "$D12"
  PATH="$VAULT:$PATH" run_bounded "$WORK/run12-$k.out" --bin "$STUB" --dir "$D12" --provider-key "$k"
  [ "$RB_RC" -eq 1 ] || fail_out "provider-key-refused $k (exit $RB_RC, want 1)" "$WORK/run12-$k.out"
  [ ! -e "$D12/stub.env" ] || fail "provider-key-refused $k (the daemon started)"
  grep -q "tm secrets exec: " "$WORK/run12-$k.out" || fail_out "provider-key-refused $k (tm's message not shown)" "$WORK/run12-$k.out"
  grep -q "refused: the vault did not supply OPENROUTER_API_KEY for key $k" "$WORK/run12-$k.out" || fail_out "provider-key-refused $k (no refusal line)" "$WORK/run12-$k.out"
  grep -q "$FAKE_KEY" "$WORK/run12-$k.out" && fail "provider-key-refused $k (a value was printed)"
done
for k in 'bad key' 'slack-bot'; do
  rc=0; out12="$(PATH="$VAULT:$PATH" "$LAUNCHER" --bin "$STUB" --dir "$D10" --provider-key "$k" --dry-run 2>&1)" || rc=$?
  [ "$rc" -eq 1 ] || fail "provider-key-refused '$k' (exit $rc, want 1)"
  case "$out12" in *"refused: --provider-key"*) ;; *) fail "provider-key-refused '$k' (no refusal): $out12" ;; esac
done
rc=0; out12="$(SANDBOX_TM_BIN="$WORK/no-such-tm" "$LAUNCHER" --bin "$STUB" --dir "$D10" --provider-key or-key --dry-run 2>&1)" || rc=$?
[ "$rc" -eq 1 ] || fail "provider-key-no-tm (exit $rc, want 1)"
case "$out12" in *"refused: --provider-key needs the tm binary"*) ;; *) fail "provider-key-no-tm (no refusal): $out12" ;; esac

# tm-bin: TM_BIN puts tm (through <dir>/bin/tm) on the daemon PATH.
TMB="$WORK/tmbin/tm"; mkdir -p "$WORK/tmbin"
printf '#!/bin/sh\necho stub-tm\n' > "$TMB"; chmod +x "$TMB"
D13="$WORK/d13"; mkdir -p "$D13"
rc=0; out13="$(TM_BIN="$TMB" "$LAUNCHER" --bin "$STUB" --dir "$D13" --dry-run 2>&1)" || rc=$?
[ "$rc" -eq 0 ] || fail "tm-bin-dry-run (exit $rc): $out13"
case "$out13" in *"PATH=$D13/bin:/usr/bin:/bin"$'\n'*) ;; *) fail "tm-bin-dry-run (PATH): $out13" ;; esac
case "$out13" in *"tm: $D13/bin/tm -> $TMB"*) ;; *) fail "tm-bin-dry-run (no tm line): $out13" ;; esac
TM_BIN="$TMB" start_stubbed "$WORK/run13.out" "$D13"
grep -q "serving socket" "$WORK/run13.out" || fail_out "tm-bin (no socket)" "$WORK/run13.out"
grep -qx "PATH=$D13/bin:/usr/bin:/bin" "$D13/stub.env" 2>/dev/null || fail "tm-bin (daemon PATH: $(grep '^PATH=' "$D13/stub.env" 2>/dev/null))"
[ "$(cat "$D13/stub.tm" 2>/dev/null)" = "$D13/bin/tm" ] || fail "tm-bin (tm resolved to '$(cat "$D13/stub.tm" 2>/dev/null)')"
[ "$("$D13/bin/tm" 2>/dev/null)" = stub-tm ] || fail "tm-bin ($D13/bin/tm does not run TM_BIN)"
"$LAUNCHER" --stop "$D13" >/dev/null 2>&1 || fail "tm-bin (--stop failed)"
wait "$SS_PID" 2>/dev/null || true

# tm-bin-refused: a TM_BIN that is missing, or not executable, exits 1.
printf '#!/bin/sh\n' > "$WORK/tmbin/noexec"
for t in "$WORK/tmbin/missing" "$WORK/tmbin/noexec" "$WORK/tmbin"; do
  rc=0; out14="$(TM_BIN="$t" "$LAUNCHER" --bin "$STUB" --dir "$D13" --dry-run 2>&1)" || rc=$?
  [ "$rc" -eq 1 ] || fail "tm-bin-refused $t (exit $rc, want 1)"
  case "$out14" in *"refused: TM_BIN is not an executable file: $t"*) ;; *) fail "tm-bin-refused $t (no refusal): $out14" ;; esac
done

# --- with-memory-* (#12707 G2): a sandbox trusty-memory beside the daemon ---
# A stub trusty-memory: a bash process (argv `<x>/bin/trusty-memory serve
# --foreground`, the token sandbox_memory_daemon.sh checks) that records its
# env and pid and serves newline-framed JSON-RPC on the socket the real daemon
# binds, answering every call with `palace not found` as trusty-memory does
# for an unknown palace. A test-owned process only; no real daemon starts.
MSTUB="$WORK/bin/trusty-memory"
cat > "$MSTUB" <<MSTUB_EOF
#!/bin/bash
env > "\$HOME/../mem.env"
echo "\$\$" > "\$HOME/../mem.pid"
"$PY" -I -c 'import json, os, socket
d = os.path.join(os.environ["TRUSTY_DATA_DIR_OVERRIDE"], "trusty-memory")
os.makedirs(d, exist_ok=True)
s = socket.socket(socket.AF_UNIX)
s.bind(os.path.join(d, "trusty-memory.sock"))
s.listen(4)
log = os.path.join(os.environ["HOME"], "..", "mem.requests")
while True:
    c, _ = s.accept()
    buf = b""
    while b"\n" not in buf:
        part = c.recv(65536)
        if not part:
            break
        buf += part
    with open(log, "a") as f:
        f.write(buf.decode(errors="replace").strip() + "\n")
    try:
        rid = json.loads(buf).get("id")
    except ValueError:
        rid = None
    reply = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32004, "message": "palace not found"}}
    c.sendall((json.dumps(reply) + "\n").encode())
    c.close()' &
kid=\$!
trap 'kill "\$kid" 2>/dev/null; exit 0' TERM INT
wait "\$kid"
MSTUB_EOF
chmod +x "$MSTUB"
# mem_probe SOCKET: 0 when SOCKET answers tools/call palace_info with JSON-RPC.
mem_probe() {
  "$PY" -I -c 'import json, socket, sys
s = socket.socket(socket.AF_UNIX)
s.settimeout(5)
s.connect(sys.argv[1])
s.sendall(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{\"name\":\"palace_info\",\"arguments\":{\"palace\":\"selftest\"}}}\n")
s.shutdown(socket.SHUT_WR)
buf = b""
while b"\n" not in buf:
    part = s.recv(65536)
    if not part:
        break
    buf += part
r = json.loads(buf)
sys.exit(0 if r.get("jsonrpc") == "2.0" and ("result" in r or "error" in r) else 1)' "$1" 2>/dev/null
}
# gone PID: PID is dead or an unreaped zombie.
gone() {
  local st
  st="$(ps -p "$1" -o stat= 2>/dev/null || true)"
  case "$st" in ''|Z*) return 0 ;; *) return 1 ;; esac
}
# A decoy outside every sandbox whose argv looks like a memory daemon's. No
# case may signal it; the trap at the top does not cover it, so it is ended here.
mkdir -p "$WORK/decoy/bin"
printf '#!/bin/sh\nwhile :; do sleep 1; done\n' > "$WORK/decoy/bin/trusty-memory"
chmod +x "$WORK/decoy/bin/trusty-memory"
"$WORK/decoy/bin/trusty-memory" serve --foreground &
MDECOY=$!
trap 'kill "$MDECOY" 2>/dev/null || :; cleanup' EXIT

# with-memory-off: no flag keeps the unreachable memory socket and makes no
# <dir>/memory (D2's run above).
grep -qx "TRUSTY_MEMORY_SOCKET=$D2/no-memory-daemon.sock" "$D2/stub.env" || fail "with-memory-off (daemon TRUSTY_MEMORY_SOCKET: $(grep '^TRUSTY_MEMORY_SOCKET=' "$D2/stub.env" 2>/dev/null))"
[ ! -e "$D2/memory" ] || fail "with-memory-off (<dir>/memory was created)"
case "$OUT1" in *"memory"*"sandbox_memory_daemon"*) fail "with-memory-off (dry run names a sandbox memory)" ;; esac

# with-memory-dry-run: names the sandbox socket and the memory launcher, and
# creates and starts nothing.
D16="$WORK/d16"; mkdir -p "$D16"
rc=0; out16="$("$LAUNCHER" --bin "$STUB" --dir "$D16" --with-memory --memory-bin "$MSTUB" --dry-run 2>&1)" || rc=$?
[ "$rc" -eq 0 ] || fail "with-memory-dry-run (exit $rc): $out16"
case "$out16" in *"TRUSTY_MEMORY_SOCKET=$D16/memory/data/trusty-memory/trusty-memory.sock"$'\n'*) ;; *) fail "with-memory-dry-run (socket): $out16" ;; esac
case "$out16" in *"sandbox_memory_daemon.sh --bin $MSTUB --dir $D16/memory"*) ;; *) fail "with-memory-dry-run (no memory launch line): $out16" ;; esac
[ ! -e "$D16/memory" ] && [ ! -e "$D16/home" ] || fail "with-memory-dry-run (the dry run created a dir)"
rc=0; "$LAUNCHER" --bin "$STUB" --dir "$D16" --memory-bin "$MSTUB" --dry-run >/dev/null 2>&1 || rc=$?
[ "$rc" -eq 2 ] || fail "with-memory-bin-alone (--memory-bin without --with-memory: exit $rc, want 2)"

# with-memory: the daemon's TRUSTY_MEMORY_SOCKET is a live socket under
# <dir>/memory that answers palace_info; the memory got no caller secret; the
# launcher probed it before starting the daemon; --stop ends both.
D17="$WORK/d17"; mkdir -p "$D17"
MS17="$D17/memory/data/trusty-memory/trusty-memory.sock"
start_stubbed "$WORK/run17.out" "$D17" --with-memory --memory-bin "$MSTUB"
grep -q "serving socket" "$WORK/run17.out" || fail_out "with-memory (no socket)" "$WORK/run17.out"
grep -qx "TRUSTY_MEMORY_SOCKET=$MS17" "$D17/stub.env" 2>/dev/null || fail "with-memory (daemon TRUSTY_MEMORY_SOCKET: $(grep '^TRUSTY_MEMORY_SOCKET=' "$D17/stub.env" 2>/dev/null))"
[ -S "$MS17" ] || fail "with-memory (no socket at $MS17)"
mem_probe "$MS17" || fail "with-memory (the sandbox memory does not answer palace_info)"
grep -q '"palace_info"' "$D17/memory/mem.requests" 2>/dev/null || fail "with-memory (the launcher did not probe palace_info)"
grep -qx "TRUSTY_DATA_DIR_OVERRIDE=$D17/memory/data" "$D17/memory/mem.env" 2>/dev/null || fail "with-memory (memory data dir override)"
grep -qx "HOME=$D17/memory/home" "$D17/memory/mem.env" 2>/dev/null || fail "with-memory (memory HOME)"
grep -qE 'fake-gh|fake-or|fake-tg|GITHUB_TOKEN|OPENROUTER|TELEGRAM' "$D17/memory/mem.env" 2>/dev/null && fail "with-memory (a caller secret reached the memory)"
c17="$(cat "$D17/stub.pid" 2>/dev/null || true)"
m17="$(cat "$D17/memory/mem.pid" 2>/dev/null || true)"
"$LAUNCHER" --stop "$D17" > "$WORK/stop17.out" 2>&1 || fail_out "with-memory-stop (--stop failed)" "$WORK/stop17.out"
wait "$SS_PID" 2>/dev/null || true
for p in $c17 $m17; do gone "$p" || fail "with-memory-stop (pid $p is alive after --stop)"; done
[ -n "$c17" ] && [ -n "$m17" ] || fail "with-memory-stop (no pid recorded: daemon [$c17], memory [$m17])"
[ ! -f "$D17/sandbox.pid" ] && [ ! -f "$D17/memory/sandbox.pid" ] || fail "with-memory-stop (a pidfile was kept)"
gone "$MDECOY" && fail "with-memory-stop (the decoy outside the sandbox was signalled)"

# with-memory-kill: the launcher dies by KILL (no teardown runs); --stop DIR
# still ends the daemon and the memory, by their recorded pids.
D18="$WORK/d18"; mkdir -p "$D18"
start_stubbed "$WORK/run18.out" "$D18" --with-memory --memory-bin "$MSTUB"
grep -q "serving socket" "$WORK/run18.out" || fail_out "with-memory-kill (no socket)" "$WORK/run18.out"
kill -KILL "$SS_PID" 2>/dev/null || true
wait "$SS_PID" 2>/dev/null || true
c18="$(cat "$D18/stub.pid" 2>/dev/null || true)"
m18="$(cat "$D18/memory/mem.pid" 2>/dev/null || true)"
if [ -z "$c18" ] || gone "$c18" || [ -z "$m18" ] || gone "$m18"; then
  fail "with-memory-kill (daemon [$c18] or memory [$m18] not running after the KILL)"
fi
"$LAUNCHER" --stop "$D18" > "$WORK/stop18.out" 2>&1 || fail_out "with-memory-kill (--stop failed)" "$WORK/stop18.out"
for p in $c18 $m18; do gone "$p" || fail "with-memory-kill (pid $p orphaned after --stop)"; done

# with-memory-daemon-fails: a daemon that exits at start takes the memory
# with it; nothing is left running.
printf '#!/bin/sh\nexit 3\n' > "$WORK/bin/tcode-dies"; chmod +x "$WORK/bin/tcode-dies"
D19="$WORK/d19"; mkdir -p "$D19"
run_bounded "$WORK/run19.out" --bin "$WORK/bin/tcode-dies" --dir "$D19" --with-memory --memory-bin "$MSTUB"
[ "$RB_RC" -eq 3 ] || fail_out "with-memory-daemon-fails (exit $RB_RC, want 3)" "$WORK/run19.out"
m19="$(cat "$D19/memory/mem.pid" 2>/dev/null || true)"
[ -n "$m19" ] || fail "with-memory-daemon-fails (the memory never started)"
for p in $m19; do gone "$p" || fail "with-memory-daemon-fails (memory pid $p orphaned)"; done
[ ! -f "$D19/memory/sandbox.pid" ] || fail "with-memory-daemon-fails (memory sandbox.pid kept)"

# with-memory-memory-fails: a memory that exits at start refuses with exit 1
# before the daemon starts.
printf '#!/bin/sh\nexit 1\n' > "$WORK/bin/tmem-dies"; chmod +x "$WORK/bin/tmem-dies"
D20="$WORK/d20"; mkdir -p "$D20"
run_bounded "$WORK/run20.out" --bin "$STUB" --dir "$D20" --with-memory --memory-bin "$WORK/bin/tmem-dies"
[ "$RB_RC" -eq 1 ] || fail_out "with-memory-memory-fails (exit $RB_RC, want 1)" "$WORK/run20.out"
grep -q "refused: the sandbox trusty-memory" "$WORK/run20.out" || fail_out "with-memory-memory-fails (no refusal line)" "$WORK/run20.out"
[ ! -e "$D20/stub.env" ] || fail "with-memory-memory-fails (the daemon started)"

# with-memory-stop-foreign: a recorded memory pid that is not this sandbox's
# memory, and a <dir>/memory symlinked to the decoy's dir, both refuse with
# exit 1 and signal nothing.
D21="$WORK/d21"; mkdir -p "$D21/memory"
echo "$MDECOY" > "$D21/memory/sandbox.pid"
rc=0; "$LAUNCHER" --stop "$D21" > "$WORK/stop21.out" 2>&1 || rc=$?
[ "$rc" -eq 1 ] || fail_out "with-memory-stop-foreign (exit $rc, want 1)" "$WORK/stop21.out"
D22="$WORK/d22"; mkdir -p "$D22"
ln -s "$WORK/decoy" "$D22/memory"
echo "$MDECOY" > "$WORK/decoy/sandbox.pid"
rc=0; "$LAUNCHER" --stop "$D22" > "$WORK/stop22.out" 2>&1 || rc=$?
[ "$rc" -eq 1 ] || fail_out "with-memory-stop-symlink (exit $rc, want 1)" "$WORK/stop22.out"
gone "$MDECOY" && fail "with-memory-stop-foreign (the decoy outside the sandbox was signalled)"

if [ -n "$FAILED" ]; then
  echo "sandbox_code_daemon_selftest: FAILED:$FAILED" >&2
  exit 1
fi
echo "sandbox_code_daemon_selftest: OK"
