#!/usr/bin/env bash
# #14140: node gate for the trusty-cloud node image.
#
# Why: the node image is accepted only on evidence from the host it runs on:
#   it builds under rootless Docker, its Landlock check passes under Docker's
#   default seccomp profile and refuses below ABI 3, it holds no secret and no
#   build toolchain, and it runs inside the --cpus/--memory it is given.
# What: bash scripts/trusty-cloud/container/gate.sh <40-hex trusty-tools SHA>
#   (a) builds the image under `docker --context rootless` with cargo -j 4,
#       from a depth-1 clone of the SHA taken from this checkout (no network
#       fetch of the source);
#   (b) runs the check at --cpus/--memory and expects `landlock: abi=N ok`,
#       N >= 3, uid/gid 1000, cwd /work, and the limits applied in the cgroup;
#   (c) runs with TRUSTY_CLOUD_FAKE_LANDLOCK_ABI=2 and expects REFUSED, exit
#       78 and nothing started; then =99 and expects the real N, not 99;
#   (d) runs `tcode --version` and expects the SHA, and asserts no ssh;
#   (e) scans the build context and the exported image for secrets, and the
#       image for cargo, rustc, gcc, cc, make, sudo and ssh;
#   (f) prints the image id (digest) and size;
#   (g) records peak memory and CPU of the build (measured inside the cargo
#       step: /usr/bin/time -v and its cgroup) and
#       of each run (the container's own cgroup), with CPU throttling;
#   (i) #14140: the in-container deadline: with stdin held open (no EOF, as
#       in a cut Studio link), `tcode serve --stdio` under TC_DEADLINE_S=5
#       ends by itself (exit 124 or 137) within the deadline + grace + 20 s,
#       `--rm` removes the container, and with no TC_DEADLINE_S start.sh
#       refuses (exit 64) and starts nothing;
#   (h) ends with one line: GATE PASS or GATE FAIL: <reason>.
#   Network: the base image, dnf repositories, rustup and crates.io during the
#   build only. No AWS API call. Env overrides (optional): TC_GATE_CPUS
#   (default 2), TC_GATE_MEMORY (default 2g), TC_GATE_LOG_DIR.
# Test: this script is the test; scan rules prove they can fire via
#   `scan_image.py selftest`, run in step (e).
set -u

fail() { echo "GATE FAIL: $*"; exit 1; }
step() { echo "== $*"; }

SHA="${1:-}"
if [ "$#" -ne 1 ] || ! [[ "$SHA" =~ ^[0-9a-f]{40}$ ]]; then
  echo "usage: bash scripts/trusty-cloud/container/gate.sh <40-hex sha>" >&2
  fail "usage: one argument, a 40-hex trusty-tools SHA"
fi

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
DOCKER=(docker --context rootless)
CPUS="${TC_GATE_CPUS:-2}"
MEMORY="${TC_GATE_MEMORY:-2g}"
JOBS=4
IMAGE="trusty-cloud-node:${SHA:0:12}"
LOG_DIR="${TC_GATE_LOG_DIR:-$HOME/.cache/trusty-cloud-gate}"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/tc-node-gate.XXXXXX")" || fail "mktemp failed"
CID=""
DEFAULT_NAME="tc-node-gate-$$"
DEADLINE_NAME="tc-node-gate-deadline-$$"
REFUSE_NAME="tc-node-gate-refuse-$$"
STEP_BOUND_S=60    # #14140: no step (i) run may hold the node window longer

cleanup() {
  [ -n "$CID" ] && "${DOCKER[@]}" rm -f "$CID" >/dev/null 2>&1
  "${DOCKER[@]}" rm -f "$DEFAULT_NAME" "$DEADLINE_NAME" "$REFUSE_NAME" >/dev/null 2>&1
  rm -rf "$WORK"
}
trap cleanup EXIT

# Bytes for a docker --memory value (b, k, m, g suffix; binary units).
to_bytes() {
  local v="${1,,}" n mult=1
  case "$v" in
    *g) mult=$((1024 * 1024 * 1024)); n="${v%g}" ;;
    *m) mult=$((1024 * 1024)); n="${v%m}" ;;
    *k) mult=1024; n="${v%k}" ;;
    *b) n="${v%b}" ;;
    *) n="$v" ;;
  esac
  [[ "$n" =~ ^[0-9]+$ ]] || return 1
  echo $((n * mult))
}

# The value under `== <name>` in a stats dump file, first line or a cpu.stat key.
stat_line() { awk -v h="== $2" '$0==h {getline; print; exit}' "$1"; }
cpu_key() { awk -v h="== cpu.stat" -v k="$2" '$0==h {f=1; next} /^== /{f=0} f && $1==k {print $2; exit}' "$1"; }

# Shell snippet run inside the container: identity, then its own cgroup files.
# shellcheck disable=SC2016 # expands inside the container, not here
STATS='echo "uid=$(id -u) gid=$(id -g) cwd=$(pwd)"; for f in memory.peak memory.max cpu.max cpu.stat; do echo "== $f"; cat "/sys/fs/cgroup/$f" 2>/dev/null || echo n/a; done'

report_run() { # label file wall_seconds
  echo "run $1: wall=${3}s mem_peak_bytes=$(stat_line "$2" memory.peak)" \
    "cpu_usage_usec=$(cpu_key "$2" usage_usec)" \
    "nr_throttled=$(cpu_key "$2" nr_throttled)" \
    "throttled_usec=$(cpu_key "$2" throttled_usec)"
}

# --- preflight -------------------------------------------------------------
step "preflight"
command -v python3 >/dev/null || fail "python3 not found on the host"
git -C "$REPO" cat-file -e "${SHA}^{commit}" 2>/dev/null \
  || fail "commit $SHA is not in $REPO (fetch it into this checkout first)"
SERVER="$("${DOCKER[@]}" version --format '{{.Server.Version}}' 2>/dev/null)" \
  || fail "docker --context rootless has no reachable daemon"
SECOPTS="$("${DOCKER[@]}" info --format '{{json .SecurityOptions}}' 2>/dev/null)"
CGV="$("${DOCKER[@]}" info --format '{{.CgroupVersion}}' 2>/dev/null)"
echo "host: kernel=$(uname -r) lsm=$(cat /sys/kernel/security/lsm 2>/dev/null || echo n/a)"
echo "docker: server=$SERVER cgroup=v$CGV security=$SECOPTS"
[[ "$SECOPTS" == *name=rootless* ]] || fail "daemon is not rootless"
[[ "$SECOPTS" =~ name=seccomp,profile=(builtin|default) ]] \
  || fail "daemon seccomp profile is not Docker's default"
[ "$CGV" = "2" ] || fail "cgroup v$CGV: limits and memory.peak need cgroup v2"
MEM_BYTES="$(to_bytes "$MEMORY")" || fail "TC_GATE_MEMORY=$MEMORY is not a size"
CPU_MAX="$(awk -v c="$CPUS" 'BEGIN { if (c+0 <= 0) exit 1; printf "%d 100000", c*100000 }')" \
  || fail "TC_GATE_CPUS=$CPUS is not a positive number"
mkdir -p "$LOG_DIR" || fail "cannot create $LOG_DIR"
BUILD_LOG="$LOG_DIR/${SHA:0:12}-$STAMP.build.log"

# --- build context: depth-1 clone of SHA, from this checkout ---------------
step "context"
CTX="$WORK/ctx"
mkdir -p "$CTX/src" "$CTX/node"
git -C "$CTX/src" init -q || fail "git init failed"
git -C "$CTX/src" fetch -q --depth 1 \
  --upload-pack='git -c uploadpack.allowAnySHA1InWant=true upload-pack' \
  "file://$REPO" "$SHA" || fail "depth-1 fetch of $SHA from $REPO failed"
git -C "$CTX/src" -c advice.detachedHead=false checkout -q --detach FETCH_HEAD \
  || fail "checkout of $SHA failed"
rm -f "$CTX/src/.git/FETCH_HEAD"
[ "$(git -C "$CTX/src" rev-parse HEAD)" = "$SHA" ] || fail "context HEAD is not $SHA"
cp "$HERE/start.sh" "$HERE/landlock-check.c" "$CTX/node/" || fail "copy node files"

# --- (e, part 1) scan rules, then the build context -------------------------
step "(e) secret scan: rules and build context"
python3 -I "$HERE/scan_image.py" selftest || fail "scan self-test: a rule did not fire"
python3 -I "$HERE/scan_image.py" context "$CTX" || fail "build context scan hit (see HIT lines)"

# --- (a) build ----------------------------------------------------------------
step "(a) build $IMAGE (cargo -j $JOBS), log $BUILD_LOG"
T0=$(date +%s)
"${DOCKER[@]}" build --progress=plain \
  --build-arg "TRUSTY_SHA=$SHA" --build-arg "CARGO_JOBS=$JOBS" \
  -t "$IMAGE" -f "$HERE/Dockerfile" "$CTX" > "$BUILD_LOG" 2>&1
BUILD_RC=$?
T1=$(date +%s)
if [ "$BUILD_RC" -ne 0 ]; then
  tail -n 40 "$BUILD_LOG"
  fail "image build failed (exit $BUILD_RC); full log $BUILD_LOG"
fi
# #14140: the cargo step measures itself (Dockerfile `tc-build-stat` lines);
# rootless BuildKit runs it outside the daemon's cgroup. A reused layer runs
# nothing and prints no stat lines.
COMPILED="$(grep -c ' Compiling ' "$BUILD_LOG")"
OWN="$(grep -c ' Compiling trusty-code v' "$BUILD_LOG")"
echo "build: wall=$((T1 - T0))s crates_compiled=$COMPILED trusty_code_compiled=$OWN"
if grep -q 'tc-build-stat sha: ' "$BUILD_LOG"; then
  grep -q "tc-build-stat sha: $SHA\$" "$BUILD_LOG" || fail "cargo step built a tree other than $SHA"
  sed -n 's/^#[0-9]* [0-9.]* tc-build-stat /build cargo-step /p' "$BUILD_LOG"
else
  echo "build: cargo step reused a cached layer; no fresh figures (see the first build's log)"
fi

# --- (f) digest, size and config ---------------------------------------------
step "(f) image facts"
read -r IMG_ID IMG_SIZE < <("${DOCKER[@]}" image inspect --format '{{.Id}} {{.Size}}' "$IMAGE") \
  || fail "image inspect failed"
echo "image: $IMAGE id=$IMG_ID size_bytes=$IMG_SIZE size_mib=$((IMG_SIZE / 1048576))"
LABEL_SHA="$("${DOCKER[@]}" image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$IMAGE")"
[ "$LABEL_SHA" = "$SHA" ] || fail "label revision is '$LABEL_SHA', not $SHA"
CFG="$("${DOCKER[@]}" image inspect --format '{{.Config.User}} {{.Config.WorkingDir}} {{json .Config.Env}}' "$IMAGE")"
[[ "$CFG" == "1000:1000 /work "* ]] || fail "image user/workdir is not 1000:1000 /work: $CFG"
if grep -Eqi 'AWS_(ACCESS|SECRET|SESSION)|TOKEN|SECRET|PASSWORD' <<< "$CFG"; then
  fail "image config env names a credential variable"
fi

# --- (e, part 2) image filesystem: secrets, toolchain, sudo ----------------
step "(e) secret and toolchain scan: image filesystem"
CID="$("${DOCKER[@]}" create "$IMAGE")" || fail "docker create failed"
"${DOCKER[@]}" export "$CID" | python3 -I "$HERE/scan_image.py" image -
SCAN_RC=("${PIPESTATUS[@]}")
"${DOCKER[@]}" rm -f "$CID" >/dev/null 2>&1; CID=""
[ "${SCAN_RC[0]}" -eq 0 ] || fail "docker export failed (exit ${SCAN_RC[0]})"
[ "${SCAN_RC[1]}" -eq 0 ] || fail "image scan hit or error (exit ${SCAN_RC[1]})"

# --- (b) the check at the given size, default seccomp ----------------------
step "(b) landlock check at --cpus $CPUS --memory $MEMORY"
T0=$(date +%s)
"${DOCKER[@]}" run --rm --cpus "$CPUS" --memory "$MEMORY" "$IMAGE" sh -c "$STATS" > "$WORK/b.out" 2>&1
RC=$?
T1=$(date +%s)
cat "$WORK/b.out"
[ "$RC" -eq 0 ] || fail "check run exited $RC"
[ "$(grep -c '^landlock: ' "$WORK/b.out")" -eq 1 ] || fail "check printed other than one landlock line"
LINE="$(grep '^landlock: ' "$WORK/b.out")"
[[ "$LINE" =~ ^landlock:\ abi=([0-9]+)\ ok$ ]] || fail "check line is '$LINE'"
ABI="${BASH_REMATCH[1]}"
[ "$ABI" -ge 3 ] || fail "abi=$ABI below 3 reported ok"
grep -qx 'uid=1000 gid=1000 cwd=/work' "$WORK/b.out" || fail "runtime identity is not uid/gid 1000 in /work"
[ "$(stat_line "$WORK/b.out" memory.max)" = "$MEM_BYTES" ] \
  || fail "memory.max is '$(stat_line "$WORK/b.out" memory.max)', not $MEM_BYTES: limit not applied"
[ "$(stat_line "$WORK/b.out" cpu.max)" = "$CPU_MAX" ] \
  || fail "cpu.max is '$(stat_line "$WORK/b.out" cpu.max)', not '$CPU_MAX': limit not applied"
report_run check "$WORK/b.out" $((T1 - T0))

# --- (c) the test hook refuses at 2 and cannot raise the real ABI -----------
step "(c) fake ABI 2 refuses; fake ABI 99 cannot raise abi=$ABI"
"${DOCKER[@]}" run --rm -e TRUSTY_CLOUD_FAKE_LANDLOCK_ABI=2 "$IMAGE" sh -c 'echo STARTED' > "$WORK/c.out" 2>&1
RC=$?
cat "$WORK/c.out"
[ "$RC" -eq 78 ] || fail "fake ABI 2 exited $RC, not 78"
[ "$(cat "$WORK/c.out")" = "landlock: abi=2 REFUSED (need >= 3) (fake)" ] \
  || fail "fake ABI 2 output is not the one REFUSED line (or the command started)"
"${DOCKER[@]}" run --rm -e TRUSTY_CLOUD_FAKE_LANDLOCK_ABI=99 "$IMAGE" sh -c 'echo STARTED' > "$WORK/c2.out" 2>&1
RC=$?
cat "$WORK/c2.out"
[ "$RC" -eq 0 ] || fail "fake ABI 99 exited $RC"
[ "$(head -n 1 "$WORK/c2.out")" = "landlock: abi=$ABI ok (fake)" ] \
  || fail "fake ABI 99 did not report the real abi=$ABI"

# --- (d) tcode --version carries the SHA ------------------------------------
step "(d) tcode --version"
T0=$(date +%s)
# shellcheck disable=SC2016 # expands inside the container
"${DOCKER[@]}" run --rm --cpus "$CPUS" --memory "$MEMORY" "$IMAGE" \
  sh -c 'tcode --version; echo "build_sha=$(cat /opt/trusty-cloud/BUILD_SHA)"; git --version; if command -v ssh >/dev/null; then echo ssh=present; else echo ssh=absent; fi; '"$STATS" \
  > "$WORK/d.out" 2>&1
RC=$?
T1=$(date +%s)
cat "$WORK/d.out"
[ "$RC" -eq 0 ] || fail "tcode --version run exited $RC"
VER="$(grep -E '^tcode ' "$WORK/d.out" | head -n 1)"
SHORT="$(sed -n 's/^tcode .*(\([0-9a-f]\{7,40\}\) .*$/\1/p' <<< "$VER")"
[ -n "$SHORT" ] && [ "${SHA#"$SHORT"}" != "$SHA" ] || fail "tcode --version '$VER' does not carry $SHA"
grep -qx "build_sha=$SHA" "$WORK/d.out" || fail "/opt/trusty-cloud/BUILD_SHA is not $SHA"
# #14140: the node clones over https; the ssh client is dropped from the image.
grep -qx 'ssh=absent' "$WORK/d.out" || fail "ssh is present in the final image"
report_run version "$WORK/d.out" $((T1 - T0))

# --- default command (information only) --------------------------------------
step "default command: tcode serve --stdio with stdin at EOF (info, 30s bound)"
timeout 30 "${DOCKER[@]}" run --rm -i --name "$DEFAULT_NAME" -e TC_DEADLINE_S=25 "$IMAGE" < /dev/null \
  > "$WORK/s.out" 2>&1
echo "default command: exit=$? first_lines:"; head -n 3 "$WORK/s.out"

# --- (i) the container's own deadline (#14140) ---------------------------------
step "(i) in-container deadline: refusal without TC_DEADLINE_S, then a hard stop with stdin open"
timeout -k 5 "$STEP_BOUND_S" "${DOCKER[@]}" run --rm -i --name "$REFUSE_NAME" "$IMAGE" < /dev/null \
  > "$WORK/i0.out" 2>&1
RC=$?
cat "$WORK/i0.out"
[ "$RC" -eq 64 ] || fail "tcode serve without TC_DEADLINE_S exited $RC, not 64"
grep -q '^start: refused: TC_DEADLINE_S' "$WORK/i0.out" || fail "no refusal line without TC_DEADLINE_S"
T0=$(date +%s)
# stdin is a pipe that never closes, so only the in-container timeout can end the run
timeout -k 5 "$STEP_BOUND_S" "${DOCKER[@]}" run --rm -i --name "$DEADLINE_NAME" -e TC_DEADLINE_S=5 \
  -e TC_KILL_GRACE_S=2 "$IMAGE" \
  < <(sleep 120) > "$WORK/i.out" 2>&1
RC=$?
T1=$(date +%s)
echo "deadline run: exit=$RC wall=$((T1 - T0))s"
[ $((T1 - T0)) -lt "$STEP_BOUND_S" ] || fail "deadline run hit the ${STEP_BOUND_S}s step bound (exit $RC is the bound's, not the container's)"
[ "$RC" -eq 124 ] || [ "$RC" -eq 137 ] || fail "deadline run exited $RC, not 124 (timeout) or 137 (killed)"
[ $((T1 - T0)) -le 27 ] || fail "deadline run took $((T1 - T0))s, more than 5 + 2 + 20"
[ -z "$("${DOCKER[@]}" ps -aq --filter "name=^${DEADLINE_NAME}\$")" ] || fail "container $DEADLINE_NAME is still there"

echo "GATE PASS"
