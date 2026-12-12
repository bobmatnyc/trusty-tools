#!/usr/bin/env bash
#
# install_trusty_assistants_signed_selftest.sh — self-test for
# scripts/install-trusty-assistants-signed.sh (#11650 slice 3d).
#
# Why: the script's job is what it does NOT touch: the `tagent` a launchd
#   Slack bot runs. An install that replaced or re-signed that file would
#   still print success, so only a check of the file itself proves the guard.
# What: runs the script against temp `--root` directories with a stub `cargo`
#   (writes `<root>/bin/ta`, records argv) and a stub `tctl` (appends a
#   "signed" line to EVERY file in its `--dir`, the way a `tctl` whose
#   assistants set still lists `tagent` would). No real build, install or
#   codesign runs. Cases:
#     tagent-untouched  a pre-existing `<root>/bin/tagent` keeps its inode,
#                       size, mtime and sha256; `ta` is installed and signed;
#                       cargo got `--bin ta` and never `tagent`; tctl saw a
#                       directory holding only `ta`; no staging dir is left
#     tagent-absent     a root with no `tagent` still has none afterwards
#     guard-trips       a cargo that rewrites `tagent` makes the script exit 1
#     refuse-bin        `--bin tagent`, `--bin ta`, `--bin=tagent` and a bare
#                       `tagent` exit 2 before cargo runs
#     fingerprint-fails a failing or empty-output `shasum` or `stat` makes the
#                       script exit 1 before cargo runs, never "unchanged"
#     path-cargo-home   `--from-source` into the cargo home exits 2 (ADR-0043)
#     sign-fail-soft    a tctl exiting 3 (no certificate) leaves `ta` in
#                       place, exits 0, and the last line of stdout and of
#                       stderr is exactly `NOT SIGNED` (#11683)
#     sign-fail-hard    a tctl exiting 1 (any other sign failure) leaves `ta`
#                       in place and exits 1 with an ERROR line (#11683)
#     old-tctl          a tctl that does not accept `trusty-assistants` (but
#                       names it outside its possible-values list, #11683) is
#                       never asked to sign; this checkout's trusty-installer
#                       is built and signs the staging dir (only `ta`)
#     signer-unbuildable  that fallback failing to build exits 1 (#11683)
#     source-argv      `--git-rev` and the registry default build the
#                       expected `cargo install` argv
#     fresh-target      cargo install gets CARGO_NET_GIT_FETCH_WITH_CLI=true,
#                       no inherited CARGO_TARGET_DIR, and a `--target-dir`
#                       that is new, empty and removed afterwards (#11733)
#     target-cleanup    a failing cargo (exit code kept) and a TERM sent to the
#                       script mid-install both leave no --target-dir behind
#                       and a non-zero exit (#11733)
#     dry-run           runs neither stub and creates nothing; the printed
#                       command shows git-CLI fetch and the fresh target dir
#     plan-agent        (#13141) a cargo-home install runs the new
#                       `ta plan install-agent --load` with its bin dir first
#                       on PATH; a failing one exits 1; a scratch root skips
#                       it; a dry run prints it and runs no ta; the script
#                       never passes `--restart` (ta decides a restart
#                       from its load stamp), including on a re-run after
#                       a run that replaced ta and then failed
#   slack-mcp mode (#12453), with stub `codesign` and `security`:
#     slack-install     `--slack-mcp-root R --git-rev SHA` runs cargo with
#                       trusty-channels, the feature and `--bin slack-mcp`,
#                       signs as com.trusty.slack-mcp, ends `INSTALLED`, and
#                       never runs tctl or touches `tagent`
#     slack-unchanged   a re-run at that rev (short or full sha) runs neither
#                       cargo nor a signing codesign, leaves the binary
#                       byte-identical and prints `UNCHANGED`
#     slack-sign-only   recorded at the rev but ad-hoc: exit 1, no cargo, no
#                       signing (there is no sign-only path)
#     slack-wrong-team  signed com.trusty.slack-mcp by another team: exit 1,
#                       not UNCHANGED, no signing
#     slack-wrong-id    signed by our team under another identifier: same
#     slack-no-sidecar  the install writes no sidecar file, and a re-run
#                       with none present prints UNCHANGED
#     url-ta/-slack/-file  a non-file:// TRUSTY_INSTALL_GIT_URL exits 2 in
#                       both modes; a file:// one prints `source: <url>`
#     slack-new-rev     another rev installs again
#     slack-no-identity no Developer ID identity exits 1, `NOT signed`
#     slack-bad-team    a Team ID with a quote exits 1, nothing signed
#     slack-refusals    no --git-rev, --from-source, --root, a short rev and
#                       the cargo home as root exit 2 before cargo runs
#     slack-dry-run     prints the cargo and codesign commands, creates nothing
#
# Usage: ./scripts/install_trusty_assistants_signed_selftest.sh
# Exit:  0 when every case behaves (or skipped off macOS); 1 naming each
#        failing case.
# Portability: bash 3.2 (macOS). The script under test is macOS-only.

# #7812: re-exec under bash when started from zsh.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

if [ "$(uname -s)" != "Darwin" ]; then
  echo "install_trusty_assistants_signed_selftest: skipped (the script is macOS-only)"
  exit 0
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
SUT="$SCRIPT_DIR/install-trusty-assistants-signed.sh"
# The codesign identifier the installer pins; `*_IDENTIFIER` keeps it out of
# the launchd-label scan (#5438).
readonly SLACK_IDENTIFIER="com.trusty.slack-mcp"
WORK="$(mktemp -d /tmp/tasig.XXXXXX)"
WORK="$(cd "$WORK" && pwd -P)"
trap 'rm -rf "$WORK"' EXIT
# The cases expect the default repo URL; an ambient override would change it.
unset TRUSTY_INSTALL_GIT_URL

FAILED=""
fail() {
  echo "FAIL: $1" >&2
  FAILED="$FAILED $1"
}

STUBS="$WORK/stubs"
mkdir -p "$STUBS"
cat > "$STUBS/cargo" <<'STUB'
#!/usr/bin/env bash
set -eu
printf '%s\n' "$*" >> "$STUB_LOG/cargo.argv"
case "${1:-}" in
  install) ;;
  build)
    # #11683: STUB_CARGO_BUILD_FAIL=1 makes the fallback signer unbuildable.
    if [ "${STUB_CARGO_BUILD_FAIL:-0}" = "1" ]; then exit 101; fi
    exit 0 ;;
  run)
    # `cargo run -p trusty-installer -- sign <set> --dir D`: sign like tctl.
    dir=""
    while [ "$#" -gt 0 ]; do
      if [ "$1" = "--dir" ]; then dir="$2"; fi
      shift
    done
    ls -A "$dir" > "$STUB_LOG/tctl.dir"
    for f in "$dir"/*; do printf 'signed\n' >> "$f"; done
    exit 0 ;;
  *) exit 97 ;;
esac
root=""
target=""
bin=""
git=""
rev=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--root" ]; then root="$2"; fi
  if [ "$1" = "--target-dir" ]; then target="$2"; fi
  if [ "$1" = "--bin" ]; then bin="$2"; fi
  if [ "$1" = "--git" ]; then git="$2"; fi
  if [ "$1" = "--rev" ]; then rev="$2"; fi
  shift
done
# #11733: the env and target dir this install was given.
{
  printf 'CARGO_NET_GIT_FETCH_WITH_CLI=%s\n' "${CARGO_NET_GIT_FETCH_WITH_CLI:-}"
  printf 'CARGO_TARGET_DIR=%s\n' "${CARGO_TARGET_DIR:-}"
  printf 'target-dir=%s\n' "$target"
  if [ -n "$target" ] && [ -d "$target" ] && [ -z "$(ls -A "$target")" ]; then
    echo "target-dir-state=empty"
  else
    echo "target-dir-state=missing-or-used"
  fi
} > "$STUB_LOG/cargo.env"
# #11733: STUB_CARGO_FAIL=<code> fails the install; STUB_CARGO_TERM=1 sends
# TERM to the script (our parent) as a Ctrl-C / kill would, then exits 0.
if [ -n "${STUB_CARGO_FAIL:-}" ]; then exit "$STUB_CARGO_FAIL"; fi
if [ "${STUB_CARGO_TERM:-0}" = "1" ]; then kill -TERM "$PPID"; exit 0; fi
# #13141: STUB_CARGO_UNCHANGED=1 is cargo's "already installed": exit 0 and
# leave the binary as it was.
if [ "${STUB_CARGO_UNCHANGED:-0}" = "1" ]; then exit 0; fi
mkdir -p "$root/bin"
rm -f "$root/bin/$bin"
printf '%s-binary\n' "$bin" > "$root/bin/$bin"
# #13141: STUB_CARGO_TA_SCRIPT=1 installs a `ta` that records its argv and
# first PATH entry, and exits STUB_TA_EXIT (the sign line lands after exit).
if [ "${STUB_CARGO_TA_SCRIPT:-0}" = "1" ] && [ "$bin" = "ta" ]; then
  cat > "$root/bin/ta" <<'TA'
#!/bin/sh
printf '%s\n' "$*" >> "$STUB_LOG/ta.argv"
printf '%s\n' "${PATH%%:*}" > "$STUB_LOG/ta.path"
exit "${STUB_TA_EXIT:-0}"
TA
fi
chmod +x "$root/bin/$bin"
if [ "$bin" = "slack-mcp" ]; then
  # #12453: the record cargo keeps, with the rev padded to a full sha.
  full="$(printf '%s%0*d' "$rev" $((40 - ${#rev})) 0)"
  printf '[v1]\n"trusty-channels 0.4.0 (git+%s?rev=%s#%s)" = ["slack-mcp"]\n' "$git" "$rev" "$full" > "$root/.crates.toml"
fi
if [ "${STUB_CARGO_TOUCH_TAGENT:-0}" = "1" ]; then
  printf 'replaced\n' > "$root/bin/tagent"
fi
STUB
cat > "$STUBS/tctl" <<'STUB'
#!/usr/bin/env bash
set -eu
if [ "${2:-}" = "-h" ] || [ "${2:-}" = "--help" ]; then
  # STUB_TCTL_OLD: a tctl from before #11632, which knows only trusty-agents;
  # its prose still names trusty-assistants, so only the possible-values list
  # may decide (#11683). The name comes last, so a reader that stops early
  # (`grep -q`) cannot SIGPIPE this stub and hide the mismatch.
  echo "      --scope <SCOPE>  Scope to act on [possible values: project, system, all]"
  if [ "${STUB_TCTL_OLD:-0}" = "1" ]; then
    echo "  <TARGET>  Which signable set to sign [possible values: trusty-search, trusty-mpm, trusty-agents]"
    echo "Developer-ID codesign; trusty-assistants is signed by scripts/install-trusty-assistants-signed.sh"
  else
    echo "  <TARGET>  Which signable set to sign [possible values: trusty-search, trusty-mpm, trusty-assistants]"
  fi
  exit 0
fi
printf '%s\n' "$*" >> "$STUB_LOG/tctl.argv"
dir=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--dir" ]; then dir="$2"; fi
  shift
done
ls -A "$dir" > "$STUB_LOG/tctl.dir"
# #11683: STUB_TCTL_FAIL=<code> makes the sign step exit <code>.
if [ "${STUB_TCTL_FAIL:-0}" != "0" ]; then exit "$STUB_TCTL_FAIL"; fi
for f in "$dir"/*; do printf 'signed\n' >> "$f"; done
STUB
# #12453: codesign marks a signed file with a line; --verify and -dv/-dvv read
# it. Like the real codesign, only -dvv prints the Authority lines.
cat > "$STUBS/codesign" <<'STUB'
#!/usr/bin/env bash
set -eu
printf '%s\n' "$*" >> "$STUB_LOG/codesign.argv"
path="${*: -1}"
case "$1" in
  --force)
    id=""; ident=""
    while [ "$#" -gt 1 ]; do
      if [ "$1" = "--identifier" ]; then id="$2"; fi
      if [ "$1" = "--sign" ]; then ident="$2"; fi
      shift
    done
    team="${ident##*(}"; team="${team%)}"
    printf 'codesigned %s %s\n' "$id" "$team" >> "$path" ;;
  --verify)
    sig="$(grep '^codesigned ' "$path" | tail -n 1 || true)"
    [ -n "$sig" ] || exit 1
    # #12453: -R=<requirement> checks the identifier and leaf OU (Team ID).
    req=""
    for a in "$@"; do case "$a" in -R=*) req="${a#-R=}" ;; esac; done
    if [ -n "$req" ]; then
      want_id="$(printf '%s' "$req" | sed -n 's/^identifier "\([^"]*\)".*/\1/p')"
      want_ou="$(printf '%s' "$req" | sed -n 's/.*leaf\[subject.OU\] = "\([^"]*\)".*/\1/p')"
      set -- $sig
      [ "$2" = "$want_id" ] && [ "$3" = "$want_ou" ] || exit 3
    fi ;;
  -dv|-dvv)
    level="$1"
    sig="$(grep '^codesigned ' "$path" | tail -n 1 || true)"
    if [ -n "$sig" ]; then
      set -- $sig
      printf 'Identifier=%s\n' "$2" >&2
      if [ "$level" = "-dvv" ]; then
        printf 'Authority=Developer ID Application: Stub Signer (%s)\n' "$3" >&2
      fi
      printf 'TeamIdentifier=%s\n' "$3" >&2
    else
      printf 'Identifier=slack_mcp-0000\nSignature=adhoc\nTeamIdentifier=not set\n' >&2
    fi ;;
  *) exit 97 ;;
esac
STUB
cat > "$STUBS/security" <<'STUB'
#!/usr/bin/env bash
if [ "${STUB_SECURITY_NONE:-0}" = "1" ]; then echo "     0 valid identities found"; exit 0; fi
printf '  1) ABCDEF0123 "Developer ID Application: Stub Signer (%s)"\n' "${STUB_SECURITY_TEAM:-TEAMSTUBX}"
echo "     1 valid identities found"
STUB
chmod +x "$STUBS/cargo" "$STUBS/tctl" "$STUBS/codesign" "$STUBS/security"

# run CASE ARGS...: run the script with the stubs first on PATH; sets $RC,
# and leaves stdout+stderr in $WORK/CASE.out and the stub logs in $WORK/CASE/.
run() {
  local name="$1"
  shift
  mkdir -p "$WORK/$name"
  RC=0
  STUB_LOG="$WORK/$name" PATH="${STUB_EXTRA_PATH:+$STUB_EXTRA_PATH:}$STUBS:/usr/bin:/bin" CARGO_HOME="$WORK/cargo-home" \
    "$SUT" "$@" > "$WORK/$name.out" 2>&1 || RC=$?
}

fp() {
  if [ ! -e "$1" ]; then echo absent; return; fi
  echo "$(stat -f '%i %z %m' "$1") $(shasum -a 256 "$1" | cut -d' ' -f1)"
}

new_root_with_tagent() {
  local root="$WORK/$1/root"
  mkdir -p "$root/bin"
  printf 'live tagent the launchd bot runs\n' > "$root/bin/tagent"
  chmod +x "$root/bin/tagent"
  touch -t 202610281508 "$root/bin/tagent"
  echo "$root"
}

# --- tagent-untouched ---------------------------------------------------
root="$(new_root_with_tagent tagent-untouched)"
before="$(fp "$root/bin/tagent")"
run tagent-untouched --from-source --root "$root"
after="$(fp "$root/bin/tagent")"
[ "$RC" -eq 0 ] || fail "tagent-untouched: exit $RC: $(cat "$WORK/tagent-untouched.out")"
[ "$before" = "$after" ] || fail "tagent-untouched: tagent changed [$before] -> [$after]"
grep -q 'signed' "$root/bin/ta" 2>/dev/null || fail "tagent-untouched: ta was not signed in place"
[ "$(cat "$WORK/tagent-untouched/tctl.dir" 2>/dev/null)" = "ta" ] \
  || fail "tagent-untouched: tctl saw [$(cat "$WORK/tagent-untouched/tctl.dir" 2>/dev/null)], not only ta"
argv="$(cat "$WORK/tagent-untouched/cargo.argv")"
case "$argv" in *"--bin ta --locked --root $root --target-dir "*) ;; *) fail "tagent-untouched: cargo argv [$argv]" ;; esac
for word in $argv; do
  [ "$word" != "tagent" ] || fail "tagent-untouched: cargo argv names tagent [$argv]"
done
case "$argv" in *"--path $SCRIPT_DIR/../crates/trusty-assistants"*|*"--path "*"/crates/trusty-assistants"*) ;; *) fail "tagent-untouched: not a path install [$argv]" ;; esac
leftover="$(find "$root" -maxdepth 1 -name '.ta-sign.*' | head -n 1)"
[ -z "$leftover" ] || fail "tagent-untouched: staging dir left behind: $leftover"

# --- tagent-absent ------------------------------------------------------
root="$WORK/tagent-absent/root"
mkdir -p "$root"
run tagent-absent --from-source --root "$root"
[ "$RC" -eq 0 ] || fail "tagent-absent: exit $RC"
[ ! -e "$root/bin/tagent" ] || fail "tagent-absent: a tagent appeared"
[ -f "$root/bin/ta" ] || fail "tagent-absent: ta not installed"

# --- guard-trips --------------------------------------------------------
root="$(new_root_with_tagent guard-trips)"
STUB_CARGO_TOUCH_TAGENT=1 run guard-trips --from-source --root "$root"
[ "$RC" -eq 1 ] || fail "guard-trips: exit $RC, want 1"
grep -q 'changed during the install' "$WORK/guard-trips.out" || fail "guard-trips: no 'changed' error"

# --- fingerprint-fails (#11650) ------------------------------------------
# A hash or stat tool that fails, or prints nothing, must stop the script:
# otherwise before == after trivially and a changed tagent goes unnoticed.
for tool in shasum stat; do
  for mode in fail empty; do
    name="fingerprint-$tool-$mode"
    mkdir -p "$WORK/$name-bin"
    if [ "$mode" = "fail" ]; then
      printf '#!/bin/sh\nexit 1\n' > "$WORK/$name-bin/$tool"
    else
      printf '#!/bin/sh\nexit 0\n' > "$WORK/$name-bin/$tool"
    fi
    chmod +x "$WORK/$name-bin/$tool"
    root="$(new_root_with_tagent "$name")"
    STUB_EXTRA_PATH="$WORK/$name-bin" run "$name" --from-source --root "$root"
    [ "$RC" -eq 1 ] || fail "$name: exit $RC, want 1"
    grep -q 'cannot fingerprint' "$WORK/$name.out" || fail "$name: no 'cannot fingerprint' error"
    ! grep -q 'unchanged' "$WORK/$name.out" || fail "$name: reported unchanged"
    [ ! -e "$WORK/$name/cargo.argv" ] || fail "$name: cargo ran"
  done
done

# --- refuse-bin ---------------------------------------------------------
i=0
for args in "--bin tagent" "--bin ta" "--bin=tagent" "tagent"; do
  i=$((i + 1))
  root="$(new_root_with_tagent "refuse-bin-$i")"
  # shellcheck disable=SC2086  # word-split on purpose
  run "refuse-bin-$i" --from-source --root "$root" $args
  [ "$RC" -eq 2 ] || fail "refuse-bin [$args]: exit $RC, want 2"
  [ ! -e "$WORK/refuse-bin-$i/cargo.argv" ] || fail "refuse-bin [$args]: cargo ran"
  grep -q 'installs only .ta.' "$WORK/refuse-bin-$i.out" || fail "refuse-bin [$args]: no refusal text"
done

# --- path-cargo-home ----------------------------------------------------
mkdir -p "$WORK/cargo-home"
run path-cargo-home --from-source
[ "$RC" -eq 2 ] || fail "path-cargo-home: exit $RC, want 2"
grep -q 'ADR-0043' "$WORK/path-cargo-home.out" || fail "path-cargo-home: no ADR-0043 refusal"
[ ! -e "$WORK/path-cargo-home/cargo.argv" ] || fail "path-cargo-home: cargo ran"

# --- sign-fail-soft -----------------------------------------------------
root="$(new_root_with_tagent sign-fail-soft)"
before="$(fp "$root/bin/tagent")"
STUB_TCTL_FAIL=3 run sign-fail-soft --from-source --root "$root"
[ "$RC" -eq 0 ] || fail "sign-fail-soft: exit $RC, want 0"
[ "$(cat "$root/bin/ta" 2>/dev/null)" = "ta-binary" ] || fail "sign-fail-soft: ta not restored unsigned"
[ "$(fp "$root/bin/tagent")" = "$before" ] || fail "sign-fail-soft: tagent changed"
grep -q 'WARNING: signing ta failed (exit 3: no Developer ID certificate)' "$WORK/sign-fail-soft.out" \
  || fail "sign-fail-soft: no warning"
[ "$(tail -n 1 "$WORK/sign-fail-soft.out")" = "NOT SIGNED" ] || fail "sign-fail-soft: last line is not 'NOT SIGNED'"
# #11683: and the last line of each stream on its own.
root="$(new_root_with_tagent sign-fail-soft-split)"
mkdir -p "$WORK/sign-fail-soft-split"
STUB_TCTL_FAIL=3 STUB_LOG="$WORK/sign-fail-soft-split" PATH="$STUBS:/usr/bin:/bin" CARGO_HOME="$WORK/cargo-home" \
  "$SUT" --from-source --root "$root" > "$WORK/sign-fail-soft-split.stdout" 2> "$WORK/sign-fail-soft-split.stderr" \
  || fail "sign-fail-soft: split-stream run exited non-zero"
[ "$(tail -n 1 "$WORK/sign-fail-soft-split.stdout")" = "NOT SIGNED" ] || fail "sign-fail-soft: last stdout line is not 'NOT SIGNED'"
[ "$(tail -n 1 "$WORK/sign-fail-soft-split.stderr")" = "NOT SIGNED" ] || fail "sign-fail-soft: last stderr line is not 'NOT SIGNED'"

# --- sign-fail-hard (#11683) -----------------------------------------------
root="$(new_root_with_tagent sign-fail-hard)"
before="$(fp "$root/bin/tagent")"
STUB_TCTL_FAIL=1 run sign-fail-hard --from-source --root "$root"
[ "$RC" -eq 1 ] || fail "sign-fail-hard: exit $RC, want 1"
[ "$(cat "$root/bin/ta" 2>/dev/null)" = "ta-binary" ] || fail "sign-fail-hard: ta not restored unsigned"
[ "$(fp "$root/bin/tagent")" = "$before" ] || fail "sign-fail-hard: tagent changed"
grep -q 'ERROR: signing ta failed (exit 1)' "$WORK/sign-fail-hard.out" || fail "sign-fail-hard: no ERROR line"

# --- old-tctl -----------------------------------------------------------
root="$(new_root_with_tagent old-tctl)"
before="$(fp "$root/bin/tagent")"
STUB_TCTL_OLD=1 run old-tctl --from-source --root "$root"
[ "$RC" -eq 0 ] || fail "old-tctl: exit $RC"
[ ! -e "$WORK/old-tctl/tctl.argv" ] || fail "old-tctl: the pre-#11632 tctl was asked to sign"
grep -q '^build --quiet -p trusty-installer --bin tctl$' "$WORK/old-tctl/cargo.argv" || fail "old-tctl: trusty-installer not built"
grep -q '^run --quiet -p trusty-installer --bin tctl -- sign trusty-assistants --dir .*/\.ta-sign\.' "$WORK/old-tctl/cargo.argv" \
  || fail "old-tctl: no fallback sign on the staging dir"
[ "$(cat "$WORK/old-tctl/tctl.dir" 2>/dev/null)" = "ta" ] || fail "old-tctl: fallback saw more than ta"
grep -q 'signed' "$root/bin/ta" || fail "old-tctl: ta not signed"
[ "$(fp "$root/bin/tagent")" = "$before" ] || fail "old-tctl: tagent changed"

# --- signer-unbuildable (#11683) -----------------------------------------
# A stale tctl plus a checkout whose tctl will not build is a broken install,
# not the no-certificate case: it must exit 1, never warn and exit 0.
root="$(new_root_with_tagent signer-unbuildable)"
before="$(fp "$root/bin/tagent")"
STUB_TCTL_OLD=1 STUB_CARGO_BUILD_FAIL=1 run signer-unbuildable --from-source --root "$root"
[ "$RC" -eq 1 ] || fail "signer-unbuildable: exit $RC, want 1"
grep -q 'could not build this checkout' "$WORK/signer-unbuildable.out" || fail "signer-unbuildable: no error"
[ "$(cat "$root/bin/ta" 2>/dev/null)" = "ta-binary" ] || fail "signer-unbuildable: ta moved or changed"
[ "$(fp "$root/bin/tagent")" = "$before" ] || fail "signer-unbuildable: tagent changed"

# --- source-argv --------------------------------------------------------
root="$WORK/git/root"
mkdir -p "$root"
run git --git-rev 0123abcd --root "$root"
case "$(cat "$WORK/git/cargo.argv")" in
  "install --git https://github.com/bobmatnyc/trusty-tools --rev 0123abcd trusty-assistants --bin ta --locked --root $root --target-dir "?*) ;;
  *) fail "source-argv git: [$(cat "$WORK/git/cargo.argv")]" ;;
esac
root="$WORK/registry/root"
mkdir -p "$root"
run registry --root "$root"
want_version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$SCRIPT_DIR/../crates/trusty-assistants/Cargo.toml" | head -n 1)"
case "$(cat "$WORK/registry/cargo.argv")" in
  "install trusty-assistants --version $want_version --bin ta --locked --root $root --target-dir "?*) ;;
  *) fail "source-argv registry: [$(cat "$WORK/registry/cargo.argv")]" ;;
esac
run bad-rev --git-rev 'main;rm' --root "$root"
[ "$RC" -eq 2 ] || fail "source-argv: a non-hex --git-rev exit $RC, want 2"

# --- fresh-target (#11733) ----------------------------------------------
# Git-CLI fetch authenticates where libgit2 cannot; a fresh target dir keeps
# a previous rev's build-script output (its commit stamp) out of the build.
root="$WORK/fresh/root"
mkdir -p "$root" "$WORK/parent-target"
CARGO_TARGET_DIR="$WORK/parent-target" run fresh --git-rev 0123abcd --root "$root"
[ "$RC" -eq 0 ] || fail "fresh-target: exit $RC: $(cat "$WORK/fresh.out")"
env_log="$(cat "$WORK/fresh/cargo.env" 2>/dev/null || true)"
printf '%s\n' "$env_log" | grep -qx 'CARGO_NET_GIT_FETCH_WITH_CLI=true' \
  || fail "fresh-target: git-CLI fetch not set [$env_log]"
printf '%s\n' "$env_log" | grep -qx 'CARGO_TARGET_DIR=' \
  || fail "fresh-target: cargo inherited CARGO_TARGET_DIR [$env_log]"
target="$(printf '%s\n' "$env_log" | sed -n 's/^target-dir=//p')"
[ -n "$target" ] && [ "$target" != "$WORK/parent-target" ] \
  || fail "fresh-target: --target-dir [$target] is missing or the parent's"
printf '%s\n' "$env_log" | grep -qx 'target-dir-state=empty' \
  || fail "fresh-target: --target-dir was not a new empty dir [$env_log]"
[ -z "$target" ] || [ ! -e "$target" ] || fail "fresh-target: $target left behind"

# --- target-cleanup (#11733) ---------------------------------------------
# The scratch --target-dir must go on a failed install and on an interrupt.
root="$WORK/tc-fail/root"
mkdir -p "$root"
STUB_CARGO_FAIL=7 run tc-fail --git-rev 0123abcd --root "$root"
[ "$RC" -eq 7 ] || fail "target-cleanup fail: exit $RC, want cargo's 7"
target="$(sed -n 's/^target-dir=//p' "$WORK/tc-fail/cargo.env")"
[ -n "$target" ] && [ ! -e "$target" ] || fail "target-cleanup fail: [$target] left behind"
[ ! -e "$WORK/tc-fail/tctl.dir" ] || fail "target-cleanup fail: signing ran after a failed install"
root="$WORK/tc-term/root"
mkdir -p "$root"
STUB_CARGO_TERM=1 run tc-term --git-rev 0123abcd --root "$root"
[ "$RC" -ne 0 ] || fail "target-cleanup term: exit 0 after TERM"
target="$(sed -n 's/^target-dir=//p' "$WORK/tc-term/cargo.env")"
[ -n "$target" ] && [ ! -e "$target" ] || fail "target-cleanup term: [$target] left behind"
[ ! -e "$WORK/tc-term/tctl.dir" ] || fail "target-cleanup term: signing ran after TERM"

# --- dry-run ------------------------------------------------------------
root="$WORK/dry/never"
run dry --git-rev 0123abcd --root "$root" --dry-run
[ "$RC" -eq 0 ] || fail "dry-run: exit $RC"
[ ! -e "$root" ] || fail "dry-run: created $root"
[ ! -e "$WORK/dry/cargo.argv" ] && [ ! -e "$WORK/dry/tctl.argv" ] || fail "dry-run: a stub ran"
dry_line="$(grep '\[DRY RUN\] .*cargo install --git' "$WORK/dry.out" || true)"
[ -n "$dry_line" ] || fail "dry-run: install command not printed"
case "$dry_line" in *"CARGO_NET_GIT_FETCH_WITH_CLI=true"*) ;; *) fail "dry-run: no git-CLI fetch [$dry_line]" ;; esac
case "$dry_line" in *"-u CARGO_TARGET_DIR"*"--target-dir <"*) ;; *) fail "dry-run: no fresh target dir [$dry_line]" ;; esac

# --- plan-agent (#13141) -------------------------------------------------
# An install into the cargo home runs the new ta's `plan install-agent --load`
# with its bin dir first on PATH; a failing one exits 1; a scratch root and a
# dry run run no ta.
chome="$(cd "$WORK/cargo-home" && pwd -P)"
STUB_CARGO_TA_SCRIPT=1 run plan-agent --git-rev 0123abcd
[ "$RC" -eq 0 ] || fail "plan-agent: exit $RC: $(cat "$WORK/plan-agent.out")"
# #13141: a new ta gets plain --load; ta itself restarts a loaded job whose
# binary differs from its load stamp, so the script passes no --restart.
[ "$(cat "$WORK/plan-agent/ta.argv" 2>/dev/null)" = "plan install-agent --load" ] \
  || fail "plan-agent: ta argv [$(cat "$WORK/plan-agent/ta.argv" 2>/dev/null)]"
[ "$(cat "$WORK/plan-agent/ta.path" 2>/dev/null)" = "$chome/bin" ] \
  || fail "plan-agent: PATH did not start with $chome/bin [$(cat "$WORK/plan-agent/ta.path" 2>/dev/null)]"
STUB_CARGO_TA_SCRIPT=1 STUB_TA_EXIT=1 run plan-agent-fails --git-rev 0123abcd
[ "$RC" -eq 1 ] || fail "plan-agent-fails: exit $RC, want 1"
grep -q 'ERROR: the plan runner agent was not installed or loaded' "$WORK/plan-agent-fails.out" \
  || fail "plan-agent-fails: no ERROR line"
# #13141: the re-run after that failure finds cargo "already installed"; it
# still hands ta --load, and the restart is ta's decision from its stamp
# (`a_replaced_ta_restarts_a_loaded_job`), which a stub ta cannot observe.
STUB_CARGO_UNCHANGED=1 run plan-agent-rerun --git-rev 0123abcd
[ "$RC" -eq 0 ] || fail "plan-agent-rerun: exit $RC: $(cat "$WORK/plan-agent-rerun.out")"
[ "$(cat "$WORK/plan-agent-rerun/ta.argv" 2>/dev/null)" = "plan install-agent --load" ] \
  || fail "plan-agent-rerun: ta argv [$(cat "$WORK/plan-agent-rerun/ta.argv" 2>/dev/null)]"
grep -q 'skipped: --root .* is not the cargo home' "$WORK/tagent-absent.out" \
  || fail "plan-agent: a scratch root was not skipped"
[ ! -e "$WORK/tagent-absent/ta.argv" ] || fail "plan-agent: a scratch root ran ta"
run plan-agent-dry --git-rev 0123abcd --dry-run
[ "$RC" -eq 0 ] || fail "plan-agent-dry: exit $RC"
grep -q "\[DRY RUN\] PATH=$chome/bin:\$PATH $chome/bin/ta plan install-agent --load" "$WORK/plan-agent-dry.out" \
  || fail "plan-agent-dry: command not printed"
[ ! -e "$WORK/plan-agent-dry/ta.argv" ] && [ ! -e "$WORK/plan-agent-dry/cargo.argv" ] || fail "plan-agent-dry: a stub ran"

# --- slack-mcp mode (#12453) ---------------------------------------------
sroot="$WORK/slack/root"
mkdir -p "$sroot/bin"
printf 'live tagent\n' > "$sroot/bin/tagent"
tagent_before="$(fp "$sroot/bin/tagent")"
run slack-install --slack-mcp-root "$sroot" --git-rev 0123abcd
[ "$RC" -eq 0 ] || fail "slack-install: exit $RC: $(cat "$WORK/slack-install.out")"
case "$(cat "$WORK/slack-install/cargo.argv" 2>/dev/null)" in
  "install --git https://github.com/bobmatnyc/trusty-tools --rev 0123abcd trusty-channels --features unrouted-slack-mcp --bin slack-mcp --locked --root $sroot --target-dir "?*) ;;
  *) fail "slack-install: cargo argv [$(cat "$WORK/slack-install/cargo.argv" 2>/dev/null)]" ;;
esac
grep -qx -- "--force --options runtime --timestamp --identifier com.trusty.slack-mcp --sign Developer ID Application: Stub Signer (TEAMSTUBX) $sroot/bin/slack-mcp" \
  "$WORK/slack-install/codesign.argv" || fail "slack-install: codesign argv [$(cat "$WORK/slack-install/codesign.argv" 2>/dev/null)]"
grep -q '^INSTALLED ' "$WORK/slack-install.out" || fail "slack-install: no INSTALLED line"
[ ! -e "$WORK/slack-install/tctl.argv" ] || fail "slack-install: tctl ran"
[ "$(fp "$sroot/bin/tagent")" = "$tagent_before" ] || fail "slack-install: tagent changed"
[ ! -e "$sroot/bin/ta" ] || fail "slack-install: ta installed"

# slack-unchanged: short and full sha both match the record.
for rev in 0123abcd 0123abcd00000000000000000000000000000000; do
  bin_before="$(fp "$sroot/bin/slack-mcp")"
  run "slack-unchanged-${#rev}" --slack-mcp-root "$sroot" --git-rev "$rev"
  out="$WORK/slack-unchanged-${#rev}"
  [ "$RC" -eq 0 ] || fail "slack-unchanged [$rev]: exit $RC: $(cat "$out.out")"
  [ ! -e "$out/cargo.argv" ] || fail "slack-unchanged [$rev]: cargo ran"
  ! grep -q -- '^--force' "$out/codesign.argv" 2>/dev/null || fail "slack-unchanged [$rev]: re-signed"
  [ "$(fp "$sroot/bin/slack-mcp")" = "$bin_before" ] || fail "slack-unchanged [$rev]: binary changed"
  grep -q "^UNCHANGED $sroot/bin/slack-mcp 0123abcd0" "$out.out" || fail "slack-unchanged [$rev]: no UNCHANGED line"
done

# no_sign CASE: the case ran no signing codesign.
no_sign() { ! grep -q -- '^--force' "$WORK/$1/codesign.argv" 2>/dev/null; }

# slack-sign-only: recorded at the rev, binary ad-hoc: refused, never signed.
printf 'slack-mcp-binary\n' > "$sroot/bin/slack-mcp"
bin_before="$(fp "$sroot/bin/slack-mcp")"
run slack-sign-only --slack-mcp-root "$sroot" --git-rev 0123abcd
[ "$RC" -eq 1 ] || fail "slack-sign-only: exit $RC, want 1: $(cat "$WORK/slack-sign-only.out")"
[ ! -e "$WORK/slack-sign-only/cargo.argv" ] || fail "slack-sign-only: cargo ran"
no_sign slack-sign-only || fail "slack-sign-only: signed a binary it did not build"
[ "$(fp "$sroot/bin/slack-mcp")" = "$bin_before" ] || fail "slack-sign-only: binary changed"
grep -q 'reinstall' "$WORK/slack-sign-only.out" || fail "slack-sign-only: no reinstall advice"

# slack_fresh CASE: SROOT is a new root with slack-mcp installed at 0123abcd.
slack_fresh() {
  SROOT="$WORK/$1/root"
  run "$1-setup" --slack-mcp-root "$SROOT" --git-rev 0123abcd
  [ "$RC" -eq 0 ] || fail "$1: setup install exit $RC: $(cat "$WORK/$1-setup.out")"
}

# slack-wrong-team / slack-wrong-id: a binary that fails the code requirement
# exits 1, is not UNCHANGED and is not re-signed (#12453 M2).
for c in "wrong-team $SLACK_IDENTIFIER OTHERTEAMX" "wrong-id com.other.tool TEAMSTUBX"; do
  # shellcheck disable=SC2086  # word-split on purpose
  set -- $c
  name="slack-$1"
  slack_fresh "$name"
  printf 'slack-mcp-binary\ncodesigned %s %s\n' "$2" "$3" > "$SROOT/bin/slack-mcp"
  bin_before="$(fp "$SROOT/bin/slack-mcp")"
  run "$name" --slack-mcp-root "$SROOT" --git-rev 0123abcd
  [ "$RC" -eq 1 ] || fail "$name: exit $RC, want 1: $(cat "$WORK/$name.out")"
  ! grep -q '^UNCHANGED' "$WORK/$name.out" || fail "$name: passed as UNCHANGED"
  no_sign "$name" || fail "$name: re-signed"
  [ "$(fp "$SROOT/bin/slack-mcp")" = "$bin_before" ] || fail "$name: binary changed"
  grep -q 'remove the binary' "$WORK/$name.out" || fail "$name: no 'remove the binary' advice"
done

# slack-no-sidecar: no sidecar file is written or needed for UNCHANGED.
slack_fresh slack-no-sidecar
[ ! -e "$SROOT/.slack-mcp.sha256" ] || fail "slack-no-sidecar: the install wrote a sidecar"
rm -f "$SROOT/.slack-mcp.sha256"
run slack-no-sidecar --slack-mcp-root "$SROOT" --git-rev 0123abcd
[ "$RC" -eq 0 ] || fail "slack-no-sidecar: exit $RC: $(cat "$WORK/slack-no-sidecar.out")"
grep -q "^UNCHANGED $SROOT/bin/slack-mcp " "$WORK/slack-no-sidecar.out" || fail "slack-no-sidecar: no UNCHANGED line"
no_sign slack-no-sidecar || fail "slack-no-sidecar: re-signed"

# --- git-url override (#12453 M1) -----------------------------------------
# Only a file:// TRUSTY_INSTALL_GIT_URL is accepted, in both modes.
root="$WORK/url-ta/root"
mkdir -p "$root"
TRUSTY_INSTALL_GIT_URL=https://example.invalid/fork run url-ta --git-rev 0123abcd --root "$root"
[ "$RC" -eq 2 ] || fail "url-ta: https override exit $RC, want 2"
[ ! -e "$WORK/url-ta/cargo.argv" ] || fail "url-ta: cargo ran"
TRUSTY_INSTALL_GIT_URL=https://example.invalid/fork run url-slack --slack-mcp-root "$WORK/url-slack/root" --git-rev 0123abcd
[ "$RC" -eq 2 ] || fail "url-slack: https override exit $RC, want 2"
[ ! -e "$WORK/url-slack/cargo.argv" ] || fail "url-slack: cargo ran"
TRUSTY_INSTALL_GIT_URL="file://$WORK/repo" run url-file --slack-mcp-root "$WORK/url-file/root" --git-rev 0123abcd
[ "$RC" -eq 0 ] || fail "url-file: exit $RC: $(cat "$WORK/url-file.out")"
grep -qx "source: file://$WORK/repo" "$WORK/url-file.out" || fail "url-file: no 'source:' line"
grep -q -- "--git file://$WORK/repo --rev 0123abcd" "$WORK/url-file/cargo.argv" 2>/dev/null || fail "url-file: cargo not given the override"

# slack-new-rev: another rev builds again.
run slack-new-rev --slack-mcp-root "$sroot" --git-rev 4567cdef
[ "$RC" -eq 0 ] || fail "slack-new-rev: exit $RC: $(cat "$WORK/slack-new-rev.out")"
grep -q -- '--rev 4567cdef trusty-channels' "$WORK/slack-new-rev/cargo.argv" 2>/dev/null || fail "slack-new-rev: cargo did not run"
grep -q '^INSTALLED .* 4567cdef' "$WORK/slack-new-rev.out" || fail "slack-new-rev: no INSTALLED line"

# slack-no-identity: fail closed.
nroot="$WORK/slack-noid/root"
STUB_SECURITY_NONE=1 run slack-no-identity --slack-mcp-root "$nroot" --git-rev 0123abcd
[ "$RC" -eq 1 ] || fail "slack-no-identity: exit $RC, want 1"
grep -q 'is NOT signed' "$WORK/slack-no-identity.out" || fail "slack-no-identity: no error"

# slack-bad-team: a team id with a quote never reaches the -R requirement.
STUB_SECURITY_TEAM='TEAM"X' run slack-bad-team --slack-mcp-root "$WORK/slack-bad-team/root" --git-rev 0123abcd
[ "$RC" -eq 1 ] || fail "slack-bad-team: exit $RC, want 1"
! grep -q '^UNCHANGED' "$WORK/slack-bad-team.out" || fail "slack-bad-team: passed as UNCHANGED"
no_sign slack-bad-team || fail "slack-bad-team: signed"
grep -q 'not alphanumeric' "$WORK/slack-bad-team.out" || fail "slack-bad-team: no error"

# slack-refusals: exit 2 before cargo runs.
mkdir -p "$WORK/cargo-home"
i=0
for args in "--slack-mcp-root $WORK/r1" \
            "--slack-mcp-root $WORK/r1 --from-source" \
            "--slack-mcp-root $WORK/r1 --git-rev 0123abcd --root $WORK/r2" \
            "--slack-mcp-root $WORK/r1 --git-rev 0123ab" \
            "--slack-mcp-root $WORK/cargo-home --git-rev 0123abcd"; do
  i=$((i + 1))
  # shellcheck disable=SC2086  # word-split on purpose
  run "slack-refuse-$i" $args
  [ "$RC" -eq 2 ] || fail "slack-refusals [$args]: exit $RC, want 2"
  [ ! -e "$WORK/slack-refuse-$i/cargo.argv" ] || fail "slack-refusals [$args]: cargo ran"
done

# slack-dry-run: prints, creates nothing.
droot="$WORK/slack-dry/never"
run slack-dry --slack-mcp-root "$droot" --git-rev 0123abcd --dry-run
[ "$RC" -eq 0 ] || fail "slack-dry-run: exit $RC"
[ ! -e "$droot" ] || fail "slack-dry-run: created $droot"
[ ! -e "$WORK/slack-dry/cargo.argv" ] && [ ! -e "$WORK/slack-dry/codesign.argv" ] || fail "slack-dry-run: a stub ran"
grep -q '\[DRY RUN\] .*cargo install --git .* trusty-channels --features unrouted-slack-mcp --bin slack-mcp --locked' "$WORK/slack-dry.out" \
  || fail "slack-dry-run: install command not printed"
grep -q '\[DRY RUN\] codesign --force --options runtime --timestamp --identifier com.trusty.slack-mcp' "$WORK/slack-dry.out" \
  || fail "slack-dry-run: codesign command not printed"

if [ -n "$FAILED" ]; then
  echo "install_trusty_assistants_signed_selftest: FAILED:$FAILED" >&2
  exit 1
fi
echo "install_trusty_assistants_signed_selftest: all cases passed"
