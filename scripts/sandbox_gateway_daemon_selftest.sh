#!/usr/bin/env bash
#
# sandbox_gateway_daemon_selftest.sh — checks for scripts/sandbox_gateway_daemon.sh. # #14756
#
# Why: the launcher's isolation promises (clean env, no dot-env-local, loopback
#   bind, refusal of production state, nothing left after stop) must be shown,
#   not assumed.
# What: with a fake python that records its env, argv and cwd, checks that
#   (1) --dry-run binds 127.0.0.1 and drops exported tokens; (2) a real run
#   passes exactly the allowlisted env, no value from a dot-env-local file in
#   the caller's cwd, the expected argv and cwd, and 0700 state; (3) a
#   dot-env-local above <dir>/home, the real home, each production path,
#   0.0.0.0, a public and a tailnet bind, and port 47620 refuse; (4) --stop of
#   a TERM-ignoring fake on a mktemp dir leaves no process and no dir.
#   (6) --enrollment copies a public enrollment in and leaves the source
#   unchanged; a missing, unreadable, non-JSON, wrongly shaped, other-account
#   or private-key file refuses with exit 1, writes nothing, prints no value.
#   (5) When the default python imports `cryptography`, the real gateway runs
#   on temp state: it listens on 127.0.0.1 only, answers an unsigned request
#   with 401/403/404 over loopback, and --stop leaves no process and no dir.
#   Production paths are only named in --dry-run refusals; nothing under the
#   real home is read, created or removed. No network beyond loopback.
# Usage: scripts/sandbox_gateway_daemon_selftest.sh
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

# Each check body is a single-quoted string `eval`ed later.
# shellcheck disable=SC2016,SC2034

if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LAUNCHER="$SCRIPT_DIR/sandbox_gateway_daemon.sh"
WORK="$(mktemp -d /tmp/tgw-selftest.XXXXXX)"
STARTED=""
# An aborted run still stops every sandbox it started, by its own --stop.
cleanup() {
  local d
  for d in $STARTED; do [ ! -e "$d/sandbox.pid" ] || "$LAUNCHER" --stop "$d" >/dev/null 2>&1 || true; done
  rm -rf "$WORK"
}
trap cleanup EXIT
FAILS=0

check() {
  if eval "$2"; then echo "ok   - $1"; else echo "FAIL - $1"; FAILS=$((FAILS + 1)); fi
}

mkdir -p "$WORK/bin" "$WORK/sb" "$WORK/caller" "$WORK/envsb/sb" "$WORK/sk"
FAKE="$WORK/bin/python3"
# A real python3 runs the launcher's --enrollment check (`-c CHECK FILE`); the fake records the rest.
REAL_PY=/opt/homebrew/bin/python3
[ -x "$REAL_PY" ] || REAL_PY="$(command -v python3 || true)"
{ echo '#!/bin/sh'
  [ -z "$REAL_PY" ] || echo "if [ \"\$2\" = \"-c\" ] && [ -n \"\$4\" ]; then exec '$REAL_PY' \"\$@\"; fi"
} > "$FAKE"
cat >> "$FAKE" <<'SH'
if [ "$2" = "-c" ]; then echo '{"uid":"1","user":"x","publicKey":"AA=="}'; exit 0; fi
env | sort > "$HOME/../env.txt"
pwd > "$HOME/../cwd.txt"
echo "$@" > "$HOME/../argv.txt"
exit 0
SH
GW="$WORK/bin/mobile_gateway.py"
: > "$GW"
chmod +x "$FAKE"
echo "SANDBOX_SENTINEL_FROM_ENV_LOCAL=leak" > "$WORK/caller/.env.local"
echo "SANDBOX_SENTINEL_FROM_ENV_LOCAL=leak" > "$WORK/envsb/.env.local"

export SLACK_BOT_TOKEN=leak OPENAI_API_KEY=leak TA_OWNER_TOKEN=leak TRUSTY_TOOLS_REPO=/nope LANG=C
DRY="$("$LAUNCHER" --python "$FAKE" --gateway "$GW" --dir "$WORK/sb" --port 40123 --dry-run 2>&1)"
check "dry run binds 127.0.0.1" '[[ "$DRY" == *"bind: 127.0.0.1:40123"* ]]'
check "dry run names the sandbox HOME" '[[ "$DRY" == *"HOME="*"/sb/home"* ]]'
check "dry run drops exported tokens" '[[ "$DRY" != *SLACK_BOT_TOKEN* && "$DRY" != *OPENAI_API_KEY* && "$DRY" != *TA_OWNER_TOKEN* && "$DRY" != *TRUSTY_TOOLS_REPO* ]]'
check "dry run starts nothing" '[[ ! -e "$WORK/sb/home" && ! -e "$WORK/sb/env.txt" ]]'

(cd "$WORK/caller" && "$LAUNCHER" --python "$FAKE" --gateway "$GW" --dir "$WORK/sb" --port 40123) > "$WORK/run.log" 2>&1 || true
ENV_SEEN="$(grep -vE '^(PWD|SHLVL|_|OLDPWD)=' "$WORK/sb/env.txt" 2>/dev/null | cut -d= -f1 | tr '\n' ' ' || true)"
check "gateway env is exactly the allowlist" '[[ "$ENV_SEEN" == "HOME LANG PATH TMPDIR TRUSTY_SANDBOX " ]]'
check "no dot-env-local value reaches the gateway" '! grep -q SANDBOX_SENTINEL "$WORK/sb/env.txt"'
check "argv is the sandbox state, log and port" '[[ "$(cat "$WORK/sb/argv.txt")" == "-I "*"/bin/mobile_gateway.py --state-dir "*"/sb/state --enrollment "*"/sb/enrollment.json --access-log "*"/sb/logs/access.jsonl serve --port 40123" ]]'
check "gateway cwd is <dir>/home" '[[ "$(cat "$WORK/sb/cwd.txt")" == *"/sb/home" ]]'
check "state dir is 0700" '[[ "$(stat -f %Lp "$WORK/sb/state" 2>/dev/null || stat -c %a "$WORK/sb/state")" == 700 ]]'
check "pidfile removed after exit" '[[ ! -e "$WORK/sb/sandbox.pid" ]]'

refuses() { "$LAUNCHER" --python "$FAKE" --gateway "$GW" --dry-run "$@" 2>&1 || true; }
OUT="$(refuses --dir "$WORK/envsb/sb")"
check "a dot-env-local above <dir>/home refuses" '[[ "$OUT" == *"refused: "*".env.local would sit above"* ]]'
OUT="$(refuses --dir "$HOME")"
check "--dir of the real home refuses" '[[ "$OUT" == *"refused: --dir"*"holds the real home"* ]]'
for prod in "Library/Application Support/Trusty Mobile Gateway" "Library/Logs/Trusty Mobile Gateway" \
  "Library/Application Support/trusty-agents" "Library/LaunchAgents"; do
  OUT="$(refuses --dir "$HOME/$prod/sandbox-selftest")"
  check "--dir inside ~/$prod refuses" '[[ "$OUT" == *"lies inside the production gateway path"* ]]'
done
OUT="$(refuses --dir "$WORK/sb" --tailnet-bind 0.0.0.0)"
check "--tailnet-bind 0.0.0.0 refuses" '[[ "$OUT" == *"refused: --tailnet-bind 0.0.0.0 is not a tailnet"* ]]'
OUT="$(refuses --dir "$WORK/sb" --tailnet-bind 8.8.8.8)"
check "--tailnet-bind of a public address refuses" '[[ "$OUT" == *"refused: --tailnet-bind 8.8.8.8 is not a tailnet"* ]]'
# A synthetic tailnet (CGNAT) address built at run time; no device address is written here.
TS_TEST_ADDR="100.$((64 + 63)).$((255)).$((254))"
OUT="$(refuses --dir "$WORK/sb" --tailnet-bind "$TS_TEST_ADDR")"
check "--tailnet-bind of a tailnet address refuses until the gateway has a host option" '[[ "$OUT" == *"binds 127.0.0.1 only"* ]]'
OUT="$(refuses --dir "$WORK/sb" --port 47620)"
check "the production port refuses" '[[ "$OUT" == *"refused: --port 47620 is the production"* ]]'

# (6) --enrollment FILE: a public enrollment is copied in, the source untouched;
# each bad file refuses with exit 1, writes nothing, and never prints a value.
check "no --enrollment: dry run names the throwaway enrollment" '[[ "$DRY" == *"enrollment: throwaway"* ]]'
if [ -n "$REAL_PY" ]; then
  EN="$WORK/en"
  mkdir -p "$EN" "$WORK/sbe"
  ME_UID="$(id -u)"; ME_USER="$(id -un)"
  # A synthetic uncompressed point (0x04 then 64 zero bytes); no real key is written.
  POINT="$(printf '\004' | cat - /dev/zero | head -c 65 | base64 | tr -d '\n')"
  printf '{"uid":"%s","user":"%s","publicKey":"%s"}' "$ME_UID" "$ME_USER" "$POINT" > "$EN/good.json"
  chmod 0444 "$EN/good.json"
  SUM_BEFORE="$(cksum < "$EN/good.json")"
  "$LAUNCHER" --python "$FAKE" --gateway "$GW" --dir "$WORK/sbe" --port 40127 --enrollment "$EN/good.json" > "$WORK/en.log" 2>&1 || true
  check "enrollment: the sandbox gateway gets the given enrollment" 'cmp -s "$EN/good.json" "$WORK/sbe/enrollment.json"'
  check "enrollment: argv names the sandbox copy" '[[ "$(cat "$WORK/sbe/argv.txt")" == *" --enrollment $WORK/sbe/enrollment.json "* || "$(cat "$WORK/sbe/argv.txt")" == *"/sbe/enrollment.json --access-log"* ]]'
  check "enrollment: the source file is unchanged" '[[ "$(cksum < "$EN/good.json")" == "$SUM_BEFORE" ]]'
  SECRETVAL="SANDBOX_PRIVATE_SENTINEL"
  printf '{"uid":"%s","user":"%s","publicKey":"%s","privateKey":"%s"}' "$ME_UID" "$ME_USER" "$POINT" "$SECRETVAL" > "$EN/priv.json"
  printf '{"uid":"%s","user":"%s","publicKey":"%s","jwk":{"kty":"EC","d":"%s"}}' "$ME_UID" "$ME_USER" "$POINT" "$SECRETVAL" > "$EN/jwk.json"
  printf '{"uid":"%s","user":"%s","publicKey":"%s","extra":"x"}' "$ME_UID" "$ME_USER" "$POINT" > "$EN/extra.json"
  printf '{"uid":"%s","user":"%s","publicKey":"%s"}' "$((ME_UID + 1))" "$ME_USER" "$POINT" > "$EN/other.json"
  printf '{"uid":"%s","user":"%s","publicKey":"AA=="}' "$ME_UID" "$ME_USER" > "$EN/short.json"
  printf '{"uid": "%s",' "$ME_UID" > "$EN/broken.json"
  printf '%s\n' "-----BEGIN PRIVATE KEY-----" "$SECRETVAL" "-----END PRIVATE KEY-----" > "$EN/pem.json"
  : > "$EN/unreadable.json"; chmod 000 "$EN/unreadable.json"
  mkdir -p "$WORK/sbr"
  # bad_enrollment FILE TEXT: a real run refuses with exit 1, the message holds TEXT and no value, and nothing is written.
  bad_enrollment() {
    local rc=0
    OUT="$("$LAUNCHER" --python "$FAKE" --gateway "$GW" --dir "$WORK/sbr" --port 40128 --enrollment "$1" 2>&1)" || rc=$?
    [ "$rc" -eq 1 ] && [[ "$OUT" == *"refused: --enrollment"*"$2"* ]] && [[ "$OUT" != *"$SECRETVAL"* ]] \
      && [[ "$OUT" != *"$POINT"* ]] && [ -z "$(ls -A "$WORK/sbr")" ]
  }
  check "enrollment-missing: a missing file refuses" 'bad_enrollment "$EN/nope.json" "is not a file"'
  check "enrollment-dir: a directory refuses" 'bad_enrollment "$EN" "is not a file"'
  if [ "$(id -u)" -ne 0 ]; then
    check "enrollment-unreadable: an unreadable file refuses" 'bad_enrollment "$EN/unreadable.json" "is not readable"'
  fi
  check "enrollment-json: invalid JSON refuses" 'bad_enrollment "$EN/broken.json" "is not valid JSON"'
  check "enrollment-pem: a PEM private key refuses without its value" 'bad_enrollment "$EN/pem.json" "is not valid JSON"'
  check "enrollment-private: a privateKey field refuses without its value" 'bad_enrollment "$EN/priv.json" "private key material (field \$.privateKey)"'
  check "enrollment-jwk: a nested JWK d field refuses without its value" 'bad_enrollment "$EN/jwk.json" "private key material (field \$.jwk.d)"'
  check "enrollment-shape: an extra field refuses" 'bad_enrollment "$EN/extra.json" "expected exactly the fields uid, user, publicKey"'
  check "enrollment-account: another uid refuses" 'bad_enrollment "$EN/other.json" "belongs to a different account"'
  check "enrollment-point: a publicKey that is not a P-256 point refuses" 'bad_enrollment "$EN/short.json" "not an uncompressed P-256 point"'
  OUT="$("$LAUNCHER" --python "$FAKE" --gateway "$GW" --dry-run --enrollment "$EN/priv.json" 2>&1 || true)"
  check "enrollment-mktemp: a refusal without --dir makes no sandbox dir" '[[ "$OUT" == *"refused: --enrollment"* && "$OUT" != *"sandbox dir:"* ]]'
  chmod 600 "$EN/unreadable.json"
else
  echo "skip - --enrollment checks: no python3"
fi

# #14756 fix round: the refusal compares file identity, not spelling. A stand-in
# production dir (SANDBOX_GATEWAY_EXTRA_REFUSE only adds to the list) is reached
# by other spellings; each real (not dry) run must exit 1 and write nothing.
PRODX="$WORK/ProdState"
mkdir -p "$PRODX/sub"
ln -s "$PRODX" "$WORK/prodlink"
DATA="/System/Volumes/Data$(cd "$WORK" && pwd -P)"
spelled() {
  local rc=0
  OUT="$(SANDBOX_GATEWAY_EXTRA_REFUSE="$PRODX" "$LAUNCHER" --python "$FAKE" --gateway "$GW" --port 40126 --dir "$1" 2>&1)" || rc=$?
  [ "$rc" -eq 1 ] && [[ "$OUT" == *"refused: --dir "*"lies inside the production gateway path"* ]] \
    && [ "$(cd "$PRODX" && ls -A)" = sub ]
}
check "prod-case: a differently cased spelling refuses" 'spelled "$WORK/prodstate/sub"'
check "prod-symlink: a symlink to a production path refuses" 'spelled "$WORK/prodlink"'
check "prod-missing: a not-yet-existing subfolder under a production path refuses" 'spelled "$WORK/prodlink/new/deeper"'
if [ -d "$DATA" ]; then
  check "prod-data-prefix: the /System/Volumes/Data spelling refuses" 'spelled "$DATA/ProdState/sub"'
  check "prod-data-missing: a missing subfolder under the Data spelling refuses" 'spelled "$DATA/ProdState/new"'
  HOMEDATA="/System/Volumes/Data$(cd "$HOME" && pwd -P)"
  OUT="$(refuses --dir "$HOMEDATA")"
  check "home-data-prefix: the real home under the Data spelling refuses" '[[ "$OUT" == *"is or holds the real home"* ]]'
else
  echo "skip - /System/Volumes/Data spellings: no such volume path"
fi

# stop_case LOG: wait for the launcher's pidfile, --stop it, prove nothing is left.
stop_case() {
  local label="$1" log="$2" bg="$3" dir="" pid="" i
  for i in $(seq 1 100); do
    dir="$(sed -n 's/^sandbox_gateway_daemon: sandbox dir: //p' "$log")"
    [ -n "$dir" ] && [ -s "$dir/sandbox.pid" ] && break
    sleep 0.1
  done
  STARTED="$STARTED $dir"
  read -r pid < "$dir/sandbox.pid" || true
  "$READY"
  "$LAUNCHER" --stop "$dir" > "$WORK/stop.log" 2>&1 || true
  wait "$bg" 2>/dev/null || true
  check "$label: --stop reports the stopped pid" '[[ "$(cat "$WORK/stop.log")" == *"stopped pid $pid"* ]]'
  check "$label: no process is left" '! kill -0 "$pid" 2>/dev/null'
  check "$label: the mktemp dir is removed" '[[ -n "$dir" && "$dir" == *"/tmp/tgw-sandbox."* && ! -e "$dir" ]]'
}

# (4) a fake that ignores TERM, on a mktemp dir (no --dir).
STUBBORN="$WORK/bin/stubborn/python3"
mkdir -p "$WORK/bin/stubborn"
cat > "$STUBBORN" <<'SH'
#!/bin/sh
if [ "$2" = "-c" ]; then echo '{}'; exit 0; fi
trap '' TERM
: > "$HOME/../ready"
while :; do sleep 0.2; done
SH
chmod +x "$STUBBORN"
"$LAUNCHER" --python "$STUBBORN" --gateway "$GW" --port 40124 > "$WORK/kill.log" 2>&1 &
# The fake must set its TERM trap first, or TERM would end it before KILL is needed.
fake_ready() { local i; for i in $(seq 1 50); do [ -e "$dir/ready" ] && break; sleep 0.1; done; }
READY=fake_ready
stop_case "fake" "$WORK/kill.log" $!

# (5) the real gateway, temp state, loopback only.
if [ -n "$REAL_PY" ] && [ -x /usr/sbin/lsof ] && env -i PATH=/usr/bin:/bin "$REAL_PY" -I -c 'import cryptography' 2>/dev/null; then
  "$LAUNCHER" > "$WORK/real.log" 2>&1 &
  # real_ready: wait for the gateway's listener, then probe it over loopback only.
  real_ready() {
    local i port listen="" code
    port="$(sed -n 's/^sandbox_gateway_daemon: bind: 127\.0\.0\.1://p' "$log")"
    for i in $(seq 1 100); do
      listen="$(/usr/sbin/lsof -nP -a -p "$pid" -iTCP -sTCP:LISTEN -Fn 2>/dev/null | sed -n 's/^n//p' || true)"
      [ -n "$listen" ] && break
      sleep 0.1
    done
    code="$(curl -s --noproxy '*' -m 5 -o /dev/null -w '%{http_code}' "http://127.0.0.1:$port/api/threads" || true)"
    check "real: listens on 127.0.0.1:$port only" '[[ -n "$port" && "$listen" == "127.0.0.1:$port" ]]'
    check "real: an unsigned loopback request is refused ($code)" '[[ "$code" == 401 || "$code" == 403 || "$code" == 404 ]]'
    # Upstream: no device can pair under the throwaway enrollment, so nothing reaches ta-chat.
    enroll="$(curl -s --noproxy '*' -m 5 -o /dev/null -w '%{http_code}' -X POST -d '{}' "http://127.0.0.1:$port/mobile/enroll" || true)"
    devices="$(env -i PATH=/usr/bin:/bin "$REAL_PY" -I -c 'import sqlite3, sys; print(sqlite3.connect(sys.argv[1]).execute("select count(*) from devices").fetchone()[0])' "$dir/state/devices.sqlite3" 2>&1 || true)"
    upstream="$(/usr/sbin/lsof -nP -a -p "$pid" -iTCP:47617 2>/dev/null || true)"
    check "real-upstream: pairing refused ($enroll), 0 devices ($devices), no ta-chat connection" '[[ "$enroll" == 4* && "$devices" == 0 && -z "$upstream" ]]'
  }
  READY=real_ready
  stop_case "real" "$WORK/real.log" $!
else
  echo "skip - real gateway: no python3 with cryptography or no lsof"
fi

[ "$FAILS" -eq 0 ] || { echo "$FAILS check(s) failed"; exit 1; }
echo "all checks passed"
