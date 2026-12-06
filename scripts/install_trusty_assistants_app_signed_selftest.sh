#!/usr/bin/env bash
#
# install_trusty_assistants_app_signed_selftest.sh — self-test for
# scripts/install-trusty-assistants-app-signed.sh (#12453).
#
# Why: the script's risks are an install that replaces a good bundle with a
#   bad one, a stale shared target dir, and an unasked launchd change. Each
#   still prints a plausible line, so only the resulting files prove them.
# What: runs the script with HOME set to a temp directory and stub `git`,
#   `cargo`, `codesign`, `ditto`, `launchctl`, `plutil` and `uname` first on
#   PATH. Nothing real is fetched, built, signed, installed or loaded. Cases:
#     install         a fresh HOME gets the bundle; cargo ran `tauri build
#                     --bundles app -- --locked` in the crate dir with a
#                     CARGO_TARGET_DIR inside a temp dir that is gone after;
#                     no staging or old bundle is left; launchctl never ran
#     replace         an existing bundle is replaced by the new build
#     verify-fails    a failing `codesign --verify` exits 1 and leaves the
#                     existing bundle untouched
#     adhoc-refused   an ad-hoc signature exits 1, bundle untouched
#     authority-refused  an `Authority=Apple Development:` signature with a
#                     Team ID exits 1, bundle untouched
#     launch-agent    writes the plist with HOME substituted and KeepAlive
#                     SuccessfulExit=false, creates the log dir, and
#                     bootstraps; a loaded job is booted out first
#     refusals        no --git-rev, a short SHA, an http TRUSTY_INSTALL_GIT_URL
#                     and an unknown flag exit 2 before cargo runs
#     dry-run         exits 0 and creates nothing
# Test: run it — `bash scripts/install_trusty_assistants_app_signed_selftest.sh`.

# Checks are eval'd strings, so their variables expand at check time.
# shellcheck disable=SC2016,SC2034
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
SCRIPT="$ROOT/scripts/install-trusty-assistants-app-signed.sh"
# Same values as the script under test (#12453).
readonly APP_IDENTIFIER="com.trusty.trusty-assistants.gui"
readonly LABEL="com.bobmatnyc.ta-app"
TEMPLATE="$ROOT/crates/trusty-assistants-app/launchd/$LABEL.plist.in"
SHA="0123456789abcdef0123456789abcdef01234567"
APP="Trusty Assistants.app"
TMP="$(mktemp -d)"
trap '[ -n "${KEEP:-}" ] || rm -rf "$TMP"' EXIT

pass=0
fail=0
ok()  { pass=$((pass + 1)); printf 'ok   %s\n' "$1"; }
bad() { fail=$((fail + 1)); printf 'FAIL %s\n' "$1"; }
check() { if eval "$2"; then ok "$1"; else bad "$1"; fi; }

STUBS="$TMP/stubs"
mkdir -p "$STUBS"
write_stub() { printf '#!/usr/bin/env bash\n%s\n' "$2" > "$STUBS/$1"; chmod +x "$STUBS/$1"; }

write_stub uname 'echo Darwin'
write_stub plutil 'exit 0'
write_stub ditto 'echo "ditto $*" >> "$STUB_LOG"; cp -R "$1" "$2"'
write_stub git '
echo "git $*" >> "$STUB_LOG"
case "$1" in
  init) mkdir -p "$3" ;;
  -C)
    dir="$2"; shift 2
    case " $* " in
      *" rev-parse "*) echo "$STUB_SHA" ;;
      *" checkout "*) mkdir -p "$dir/crates/trusty-assistants-app/launchd"
                cp "$STUB_TEMPLATE" "$dir/crates/trusty-assistants-app/launchd/" ;;
    esac ;;
esac'
write_stub cargo '
if [ "$1 $2" = "tauri --version" ]; then echo "tauri-cli 2.0.0"; exit 0; fi
echo "cargo $* cwd=$PWD target=$CARGO_TARGET_DIR" >> "$STUB_LOG"
echo "$CARGO_TARGET_DIR" > "$STUB_DIR/target-dir"
exe="$CARGO_TARGET_DIR/release/bundle/macos/Trusty Assistants.app/Contents/MacOS"
mkdir -p "$exe"; echo new > "$exe/Trusty Assistants"'
write_stub codesign '
echo "codesign $*" >> "$STUB_LOG"
if [ "$1" = "--verify" ]; then exit "${STUB_VERIFY_RC:-0}"; fi
echo "Identifier=$STUB_IDENTIFIER" >&2
if [ -n "${STUB_ADHOC:-}" ]; then echo "Signature=adhoc" >&2; echo "TeamIdentifier=not set" >&2
else echo "Authority=${STUB_AUTHORITY:-Developer ID Application}: Test (ABCDE12345)" >&2; echo "TeamIdentifier=ABCDE12345" >&2; fi'
write_stub launchctl '
echo "launchctl $*" >> "$STUB_LOG"
case "$1" in
  print) [ -f "$STUB_DIR/loaded" ] ;;
  bootout) rm -f "$STUB_DIR/loaded" ;;
esac'

# run_case NAME [env...] -- [args...]: fresh HOME and log, then the script.
run_case() {
    CASE="$TMP/$1"; shift
    mkdir -p "$CASE/home"
    : > "$CASE/log"
    local envs=()
    while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do envs+=("$1"); shift; done
    shift
    env "${envs[@]+"${envs[@]}"}" HOME="$CASE/home" PATH="$STUBS:$PATH" TMPDIR="$CASE" \
        STUB_LOG="$CASE/log" STUB_DIR="$CASE" STUB_SHA="$SHA" STUB_TEMPLATE="$TEMPLATE" STUB_IDENTIFIER="$APP_IDENTIFIER" \
        bash "$SCRIPT" "$@" > "$CASE/out" 2> "$CASE/err"
    RC=$?
}
dest() { printf '%s/home/Applications/%s' "$CASE" "$APP"; }
exe()  { printf '%s/Contents/MacOS/Trusty Assistants' "$(dest)"; }
seed_old() { mkdir -p "$(dirname "$(exe)")"; echo old > "$(exe)"; }

# install
run_case install -- --git-rev "$SHA"
check "install: exit 0" '[ "$RC" = 0 ]'
check "install: bundle installed" '[ "$(cat "$(exe)")" = new ]'
check "install: cargo argv" 'grep -q "^cargo tauri build --bundles app -- --locked cwd=.*/src/crates/trusty-assistants-app " "$CASE/log"'
check "install: fresh target dir removed" '[ -n "$(cat "$CASE/target-dir")" ] && [ ! -e "$(cat "$CASE/target-dir")" ]'
check "install: target dir not inherited" 'case "$(cat "$CASE/target-dir")" in "$CASE"/ta-app-install.*) true ;; *) false ;; esac'
check "install: git fetched the rev" 'grep -q "fetch -q --depth 1 https://github.com/bobmatnyc/trusty-tools $SHA" "$CASE/log"'
check "install: no staging or old bundle left" '[ -z "$(ls -A "$CASE/home/Applications" | grep -v "^$APP\$")" ]'
check "install: launchctl untouched" '! grep -q "^launchctl" "$CASE/log"'
check "install: last line INSTALLED" '[ "$(tail -n 1 "$CASE/out")" = "INSTALLED $(dest) at $SHA" ]'

# replace
CASE="$TMP/replace"; mkdir -p "$CASE/home"; seed_old
run_case replace -- --git-rev "$SHA"
check "replace: exit 0" '[ "$RC" = 0 ]'
check "replace: new bundle in place" '[ "$(cat "$(exe)")" = new ]'

# verify-fails
CASE="$TMP/verify"; mkdir -p "$CASE/home"; seed_old
run_case verify STUB_VERIFY_RC=1 -- --git-rev "$SHA"
check "verify-fails: exit 1" '[ "$RC" = 1 ]'
check "verify-fails: old bundle untouched" '[ "$(cat "$(exe)")" = old ]'
check "verify-fails: no ditto" '! grep -q "^ditto" "$CASE/log"'

# adhoc-refused
CASE="$TMP/adhoc"; mkdir -p "$CASE/home"; seed_old
run_case adhoc STUB_ADHOC=1 -- --git-rev "$SHA"
check "adhoc-refused: exit 1" '[ "$RC" = 1 ]'
check "adhoc-refused: old bundle untouched" '[ "$(cat "$(exe)")" = old ]'

# authority-refused: a Team ID alone is not enough; the authority must be Developer ID
CASE="$TMP/authority"; mkdir -p "$CASE/home"; seed_old
run_case authority "STUB_AUTHORITY=Apple Development" -- --git-rev "$SHA"
check "authority-refused: exit 1" '[ "$RC" = 1 ]'
check "authority-refused: old bundle untouched" '[ "$(cat "$(exe)")" = old ]'
check "authority-refused: names the authority" 'grep -q "not signed by a Developer ID Application certificate" "$CASE/err"'

# launch-agent (job already loaded)
CASE="$TMP/agent"; mkdir -p "$CASE/home"; touch "$CASE/loaded"
run_case agent -- --git-rev "$SHA" --launch-agent
PL="$CASE/home/Library/LaunchAgents/$LABEL.plist"
check "launch-agent: exit 0" '[ "$RC" = 0 ]'
check "launch-agent: plist written" '[ -f "$PL" ]'
check "launch-agent: HOME substituted" '! grep -q __HOME__ "$PL" && grep -q "<string>$CASE/home/Applications/Trusty Assistants.app/Contents/MacOS/Trusty Assistants</string>" "$PL"'
check "launch-agent: KeepAlive relaunches only after a crash" '[ "$(tr -d " \n" < "$PL" | grep -o "<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>")" != "" ]'
check "launch-agent: log dir created" '[ -d "$CASE/home/Library/Logs/trusty-assistants-app" ]'
check "launch-agent: bootout then bootstrap" '[ "$(grep -E "^launchctl boot" "$CASE/log" | cut -d" " -f2 | tr "\n" " ")" = "bootout bootstrap " ]'
check "launch-agent: bootstrap names the plist" 'grep -q "^launchctl bootstrap gui/$(id -u) $PL\$" "$CASE/log"'

# refusals
run_case r1 -- ; check "refusal: no --git-rev exits 2" '[ "$RC" = 2 ]'
run_case r2 -- --git-rev 0123abc; check "refusal: short sha exits 2" '[ "$RC" = 2 ]'
run_case r3 TRUSTY_INSTALL_GIT_URL=https://example.invalid/repo -- --git-rev "$SHA"
check "refusal: non-file URL exits 2" '[ "$RC" = 2 ]'
run_case r4 -- --git-rev "$SHA" --app-dir /tmp; check "refusal: unknown flag exits 2" '[ "$RC" = 2 ]'
check "refusals: cargo never ran" '! grep -qh "^cargo" "$TMP"/r[1-4]/log'

# dry-run
run_case dry -- --git-rev "$SHA" --launch-agent --dry-run
check "dry-run: exit 0" '[ "$RC" = 0 ]'
check "dry-run: HOME untouched" '[ -z "$(ls -A "$CASE/home")" ]'
check "dry-run: nothing ran" '[ ! -s "$CASE/log" ]'

printf '\n%d passed, %d failed\n' "$pass" "$fail"
[ "$fail" = 0 ]
