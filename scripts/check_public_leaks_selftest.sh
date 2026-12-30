#!/usr/bin/env bash
# check_public_leaks_selftest.sh — proves `check_content.py public-leaks` can fail.
#
# This file is scanned by the guard like any other, so every planted line is
# spliced at run time ("${J}" is empty) and its source text matches nothing.
# The private name is the synthetic word "zorp"; no real name appears here.
#
# Cases, each in a fresh temp git repo holding copies of the scripts under test:
#   clean                 no hit, empty baseline              OK
#   new-hit               a planted hit, not baselined        FAIL
#   new-hit-<ID>          one planted line per pattern id     FAIL naming the id
#   users-<form>          a named home, SharedFoo, shared, a  FAIL OPERATOR_PATH
#                         bare Shared, Shared/<name>, ../,
#                         //, .tsbx; the Shared/.tsb root     OK
#   new-hit-host-<form>   myhost, printer, host.env .local,   FAIL HOSTNAME
#                         a host under .local.<label>
#   not-host-<form>       self field, self.local.x, threading,  OK
#                         bare env-local file
#   ruling-via            a dated owner ruling "via" a relay  FAIL RULING_DATED
#   pub-hit-<ID>          a PUB_* line under docs/            FAIL naming the id
#   pub-unscoped-<ID>     the same line outside docs/         OK
#   pub-clean             ADR/issue/SPEC ids, a SHA, D-words  OK
#   baselined             the same hit, baselined             OK
#   count-grew            a second hit in a baselined file    FAIL
#   count-shrank          one of two baselined hits removed   OK, with a shrink note
#   stale                 a baseline entry with no hit left   FAIL STALE_BASELINE
#   staged-paths(-hit)    path mode scans only the named file
#   rel-paths-<form>      root- or cwd-relative paths from a  the given files
#                         subdirectory                        are scanned
#   paths-zero-scanned    paths given, none scanned           FAIL SCAN_PATHS
#   paths-some-missing    one given path not found            OK, counted
#   paths-outside-root    a given path outside the repo       FAIL SCAN_PATHS
#   paths-baseline-only   only the gate's own baseline file   OK, excluded by design
#   paths-dir-unscannable a directory given, nothing scanned  FAIL SCAN_PATHS
#   paths-dir-named       a directory beside a scanned file   OK, named on stderr
#   rel-paths-shadow      the name exists under cwd and root  both scanned
#   own-path-home         a file under a home/ dir, no baseline row  OK (#11641)
#   own-path-content-hit  an operator path in that file's content    FAIL
#   private-path          a path spelling the private name           FAIL PRIVATE_NAME
#   brief-path            a clean file under the briefs dir          FAIL BRIEF_PATH
#   own-path-home-root    a path rooted at a home/<user> dir         FAIL OPERATOR_PATH
#   own-path-users        a path holding the -Users-<user> form      FAIL OPERATOR_PATH
#   own-path-pub          a docs/ path spelling a PUB_* class        FAIL PUB_OWNER_RULING
#   private-<form>        the name camel, glued, with digits, plural, hyphen,
#                         underscore, URL and @ forms         FAIL PRIVATE_NAME
#   private-near-miss     a different word                    OK
#   private-baselined     a PRIVATE_NAME row in the baseline  FAIL (never baselined)
#   private-update        --update-baseline writes no PRIVATE_NAME row
#   private-no-plaintext  the name is not in the output or baseline
#   private-allowlisted   the hit's (path, token) is allowlisted OK
#   private-allow-other-token  same path, a different name    FAIL PRIVATE_NAME
#   private-allow-other-path   same token, another file       FAIL PRIVATE_NAME
#   private-allow-count-grew   one more hit than the row's count  FAIL
#   private-allow-nested-names a run holding two nested names counts once  OK
#   private-allow-count-shrank fewer hits than the count     OK, with a shrink note
#   private-allow-duplicate    a repeated (path, token) row   FAIL
#   private-allow-stale   an allowlist row with no hit        FAIL STALE_ALLOWLIST
#   private-allow-reason  an allowlist row with no #N reason  FAIL
#   private-allow-digest  the hit's path given as sha256:<hex> OK
#   private-allow-digest-stale  a sha256 row matching no hit  FAIL STALE_ALLOWLIST
#   private-unset-local   variable unset, outside CI          OK, lane NOT RUN
#   private-<x>-local     names file missing, a directory,    FAIL PATTERNS
#                         undecodable or empty, outside CI
#   private-absent-ci     no names file, CI=true              FAIL
#   private-empty-ci      empty names file, GITHUB_ACTIONS    FAIL
#   private-strict-<x>    PUBLIC_LEAK_REQUIRE_PRIVATE_NAMES=1 or --require-private-names:
#                         unset FAIL PATTERNS; a good names file RUN;
#                         a value other than 1 or 0 FAIL USAGE
#   paths-one-arg-list    a path list passed as one argument  FAIL SCAN_PATHS
#   result-line-<x>       one well-formed result line on OK, FAIL and early FAIL
#   update-baseline       --update-baseline then a plain run  OK
#   direct-run-refused    python3 scripts/public_leaks.py     exit 2, names the command
#
# Exit: 0 when every case holds; 1 naming each case that did not.
# Test: this IS the test; wired into .github/workflows/ci.yml (public-leaks job).

if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail

SRC="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/public-leaks-selftest.XXXXXX")"
trap 'rm -rf "$TMP_ROOT"' EXIT
fail=0
REPO=""
LAST=""
J=""
EH="E${J}VO_HOST"  # spliced, like every planted line
NAMES="$TMP_ROOT/names.txt"
TOK="sha256:$(printf %s zorpcorp | shasum -a 256 | cut -d' ' -f1)"  # allowlist rows store the token digest
printf '# synthetic\nzorp\n' >"$NAMES"

new_repo() {
  REPO="$TMP_ROOT/$1"
  mkdir -p "$REPO/scripts/lib"
  cp "$SRC/lib/require_full.sh" "$REPO/scripts/lib/"
  git -C "$REPO" init -q -b main
  local f
  for f in check_content.py content_probe_lint.py public_leaks.py public_leak_patterns.txt; do
    cp "$SRC/$f" "$REPO/scripts/"
  done
  printf '# baseline\n' >"$REPO/scripts/public_leak_baseline.tsv"
  w doc.md '# a clean public page'
}

# w <rel> <line>... — write a file and track it.
w() {
  local rel="$1"
  shift
  mkdir -p "$(dirname "$REPO/$rel")"
  printf '%s\n' "$@" >"$REPO/$rel"
  git -C "$REPO" add "$rel"
}

# #12444: the one machine-readable result line, as documented in scripts/public_leaks.py.
RESULT_RE='^public-leaks: scanned=([0-9]+|-) given=[0-9]+ excluded=([0-9]+|-) baselined=([0-9]+|-) private_names=(RUN|NOT_RUN) result=(OK|FAIL)$'

# result <case> <exact line> — LAST holds exactly one well-formed result line, and it is this one.
result() {
  local n
  n="$(printf '%s\n' "$LAST" | grep -cE "$RESULT_RE" || true)"
  if [[ "$n" != 1 ]] || ! printf '%s\n' "$LAST" | grep -qxF "$2"; then
    echo "FAIL $1: want exactly one result line '$2', found $n well-formed:"
    printf '%s\n' "$LAST" | sed 's/^/    /'
    fail=1
  else
    echo "ok   $1"
  fi
}

base() { printf '%s\t%s\t%s\n' "$1" "$2" "$3" >>"$REPO/scripts/public_leak_baseline.tsv"; }

# expect <case> <exit> <needle> [VAR=value...] — run the gate outside CI unless overridden.
# ARGS is word-split; ONEARG is passed as one argument (#12444).
expect() {
  local name="$1" want="$2" needle="$3" out rc
  shift 3
  set +e
  # #12444: SUBDIR runs the gate from a subdirectory of the repo.
  out="$(cd "$REPO/${SUBDIR:-}" && env -u CI -u GITHUB_ACTIONS -u PUBLIC_LEAK_PRIVATE_NAMES_FILE -u PUBLIC_LEAK_REQUIRE_PRIVATE_NAMES "$@" \
    python3 "$REPO/scripts/check_content.py" public-leaks ${ARGS:-} ${ONEARG:+"$ONEARG"} 2>&1)"
  rc=$?
  set -e
  if [[ "$rc" != "$want" || "$out" != *"$needle"* ]]; then
    echo "FAIL $name: exit $rc (want $want), output lacks '$needle':"
    printf '%s\n' "$out" | sed 's/^/    /'
    fail=1
  else
    echo "ok   $name"
  fi
  LAST="$out"
}

new_repo clean
expect clean 0 "1 file(s) scanned, 0 baselined hit(s) — OK"
result result-line-ok "public-leaks: scanned=1 given=0 excluded=0 baselined=0 private_names=NOT_RUN result=OK"

HOST_LINE="run it on evo${J}-linux first"
new_repo new-hit
w notes.md "$HOST_LINE"
expect new-hit 1 "FAIL ${EH}: notes.md:1: 1 hit(s), baseline allows 0"
result result-line-fail "public-leaks: scanned=2 given=0 excluded=0 baselined=1 private_names=NOT_RUN result=FAIL"

while IFS='|' read -r id line; do
  id="$(eval "printf '%s' \"$id\"")"
  new_repo "class-$id"
  w planted.md "$(eval "printf '%s' \"$line\"")"
  expect "new-hit-$id" 1 "FAIL $id: planted.md:1"
done <<'EOF'
OPERATOR_PATH|see /Users${J}/jdoe/src
GH_CONFIG_DIR|GH_CONFIG_DIR=~/.config/gh${J}-work
TAILNET_IP|ssh 100.${J}101.2.3
HOSTNAME|ssh build.${J}lan
RIG_SPEC|benchmarked on a Mac${J} Studio
ARCH_ID|tracked as ar${J}-Q1z today
RULING_DATED|per the owner ruling${J} 2030-01-02
BRIEF_PATH|written to docs/${J}briefs/x.md
E${J}VO_HOST|build on E${J}VO tonight
ORG_ALIAS|git clone git@github${J}-work:org/repo
EMAIL|mail jdoe@${J}corp.io
SLACK_ID|ping U0123${J}ABCD9 now
EOF

# Only the tutorial sandbox root /Users/Shared/.tsb passes; a named home, any
# other path in the macOS Shared folder, and every near-miss still fire.
while IFS='|' read -r form rc line; do
  new_repo "users-$form"
  w planted.md "$(eval "printf '%s' \"$line\"")"
  if [[ "$rc" == 0 ]]; then
    expect "users-$form" 0 "0 baselined hit(s) — OK"
  else
    expect "users-$form" 1 "FAIL OPERATOR_PATH: planted.md:1"
  fi
done <<'EOF'
named|1|see /Users${J}/jdoe/src
shared|0|see /Users${J}/Shared/.tsb/t.x
shared-prefix|1|see /Users${J}/SharedFoo/x
shared-lower|1|see /Users${J}/shared/x
shared-bare|1|see /Users${J}/Shared now
shared-dotdot|1|see /Users${J}/Shared/../jdoe/x
shared-double-slash|1|see /Users${J}/Shared//jdoe
shared-named|1|see /Users${J}/Shared/jdoe/x
shared-tsbx|1|see /Users${J}/Shared/.tsbx/x
shared-tsb-root|0|see /Users${J}/Shared/.tsb/t.abcdefgh/h
EOF

# #12395: a real host fires, including one named under the env-local file name.
# #12397: a host under `.local.<label>` fires too.
while IFS='|' read -r form line; do
  new_repo "host-$form"
  w planted.md "$(eval "printf '%s' \"$line\"")"
  expect "new-hit-host-$form" 1 "FAIL HOSTNAME: planted.md:1"
done <<'EOF'
myhost|ssh myhost.${J}local now
printer|print to printer.${J}local:631
env-local|ssh host.env.${J}local now
local-lan|ssh mybox.${J}local.${J}lan
local-fqdn|see host.${J}local.${J}example.com
EOF

# #12395: a field access and a bare env-local file name are not hosts.
# #12397: nor is a dotted attribute under self.local.
while IFS='|' read -r form line; do
  new_repo "not-host-$form"
  w planted.md "$(eval "printf '%s' \"$line\"")"
  expect "not-host-$form" 0 "0 baselined hit(s) — OK"
done <<'EOF'
self-field|if self.${J}local {
self-attr|v = self.${J}local.${J}x
threading|tls = threading.${J}local()
env-file-start|.env.${J}local holds the keys
env-file-slash|cp ~/.env.${J}local /tmp
env-file-quote|let p = \".env.${J}local\";
EOF

# #12348: a dated owner ruling with words before the date fires RULING_DATED.
new_repo ruling-via
w planted.md "(owner ruling${J} via the Architect, 2030-01-02)"
expect ruling-via 1 "FAIL RULING_DATED: planted.md:1"

# #11720: PUB_* classes bind published paths (docs/, website/src/content/) only.
while IFS='|' read -r id line; do
  new_repo "pub-$id"
  w docs/planted.md "$(eval "printf '%s' \"$line\"")"
  expect "pub-hit-$id" 1 "FAIL $id: docs/planted.md:1"
  w notes.md "$(eval "printf '%s' \"$line\"")"
  ARGS="notes.md" expect "pub-unscoped-$id" 0 "0 baselined hit(s) — OK"
done <<'EOF'
PUB_IL_ID|goal xx${J}-T4d is next
PUB_DECISION_ID|per the ruling D${J}8d the cap holds
PUB_OWNER_RULING|kept by owner${J} ruling
EOF

new_repo pub-clean
w website/src/content/tools/x.md 'ADR-0075 and #11720 amend SPEC-OKF-01 at c1eed98441d.' \
  'Decisions D1 to D4 hold; see ADR-0028 D6 and Dashboard design (DOC-82).' \
  'Deploy the Daemon; a non-owner cannot re-Add it; ADR-0041 Decision D2 stands.'
expect pub-clean 0 "2 file(s) scanned, 0 baselined hit(s) — OK"

new_repo baselined
w notes.md "$HOST_LINE"
base notes.md ${EH} 1
expect baselined 0 "1 baselined hit(s) — OK"

new_repo count-grew
w notes.md "$HOST_LINE" "$HOST_LINE"
base notes.md ${EH} 1
expect count-grew 1 "FAIL ${EH}: notes.md:1: 2 hit(s), baseline allows 1"

new_repo count-shrank
w notes.md "$HOST_LINE"
base notes.md ${EH} 2
expect count-shrank 0 "1 baseline count(s) can shrink"

new_repo stale
base doc.md ${EH} 1
expect stale 1 "FAIL STALE_BASELINE: doc.md ${EH}: no hit left — delete the entry"

new_repo staged-paths
w notes.md "$HOST_LINE"
ARGS="doc.md" expect staged-paths 0 "1 file(s) scanned"
ARGS="notes.md" expect staged-paths-hit 1 "FAIL ${EH}: notes.md:1"
result result-line-paths-fail "public-leaks: scanned=1 given=1 excluded=0 baselined=1 private_names=NOT_RUN result=FAIL"

# #12444: root-relative paths given from a subdirectory are scanned, not dropped.
new_repo rel-paths
w notes.md "$HOST_LINE"
w sub/x.md 'a clean sub page'
SUBDIR=sub ARGS="doc.md notes.md" expect rel-paths-subdir-hit 1 "FAIL ${EH}: notes.md:1"
SUBDIR=sub ARGS="doc.md sub/x.md" expect rel-paths-subdir-count 0 "2 file(s) scanned of 2 path(s) given"
SUBDIR=sub ARGS="x.md" expect rel-paths-cwd-relative 0 "1 file(s) scanned of 1 path(s) given"
# #12444: paths given but none scanned fails, naming the cause; never clean.
ARGS="gone.md" expect paths-zero-scanned 1 "FAIL SCAN_PATHS: 0 of 1 given path(s) scanned"
ARGS="doc.md gone.md" expect paths-some-missing 0 "1 file(s) scanned of 2 path(s) given"
ARGS="$TMP_ROOT/names.txt" expect paths-outside-root 1 "FAIL SCAN_PATHS: outside the scan root"
# #12444: the gate's own files are excluded by design; a commit of only those passes.
ARGS="scripts/public_leak_baseline.tsv" expect paths-baseline-only 0 "0 file(s) scanned of 1 path(s) given; 1 excluded by design"
SUBDIR=scripts ARGS="public_leak_baseline.tsv" expect paths-baseline-only-subdir 0 "0 file(s) scanned of 1 path(s) given; 1 excluded by design"
ARGS="sub" expect paths-dir-unscannable 1 "FAIL SCAN_PATHS: 0 of 1 given path(s) scanned"
# #12444: a whole path list in one argument (an unsplit shell variable) names no file and fails.
ONEARG="doc.md notes.md" expect paths-one-arg-list 1 "FAIL SCAN_PATHS: 0 of 1 given path(s) scanned: 1 not found"
ARGS="doc.md sub" expect paths-dir-named 0 "1 given path(s) not a regular file, not scanned: sub"
# #12444: a relative path naming a file under both the cwd and the root scans both.
new_repo rel-paths-shadow
w n.md "$HOST_LINE"
w sub/n.md 'a clean sub page'
SUBDIR=sub ARGS="n.md" expect rel-paths-shadow 1 "FAIL ${EH}: n.md:1"
result rel-paths-shadow-count "public-leaks: scanned=2 given=1 excluded=0 baselined=1 private_names=NOT_RUN result=FAIL"

# #11641: a home/ dir below the root is no OPERATOR_PATH hit in a path.
HOME_FILE="src/tui/home${J}/mod.rs"
new_repo own-path-home
w "$HOME_FILE" '// renders the home screen'
expect own-path-home 0 "2 file(s) scanned, 0 baselined hit(s) — OK"
w "$HOME_FILE" "// reads /home${J}/jdoe/.config"
expect own-path-content-hit 1 "FAIL OPERATOR_PATH: $HOME_FILE:1: 1 hit(s), baseline allows 0"
new_repo private-path
w zorp/notes.md '# a clean page'
expect private-path 1 "FAIL PRIVATE_NAME: zorp/notes.md:0" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
new_repo brief-path
w "docs/${J}briefs/x.md" '# a clean page'
expect brief-path 1 "FAIL BRIEF_PATH: docs/${J}briefs/x.md:0"
# #11641: a path carrying a home form, or a PUB_* class under docs/, still fails.
new_repo own-path-home-root
w "home${J}/jdoe/notes.md" '# a clean page'
expect own-path-home-root 1 "FAIL OPERATOR_PATH: home${J}/jdoe/notes.md:0"
new_repo own-path-users
w "projects/-Users${J}-jdoe-repo/notes.md" '# a clean page'
expect own-path-users 1 "FAIL OPERATOR_PATH: projects/-Users${J}-jdoe-repo/notes.md:0"
new_repo own-path-pub
w "docs/owner${J}-ruling-cap.md" '# a clean page'
expect own-path-pub 1 "FAIL PUB_OWNER_RULING: docs/owner${J}-ruling-cap.md:0"

# The private-name class: every glued form of the synthetic name.
while IFS='|' read -r form line; do
  new_repo "private-$form"
  w notes.md "$line"
  expect "private-$form" 1 "FAIL PRIVATE_NAME: notes.md:1" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
  if [[ "$LAST" == *orp* ]]; then echo "FAIL private-$form-no-plaintext"; fail=1; fi
done <<'EOF'
camel|built for ZorpCorp clients
glued|the zorpinc account
digits|cloned zorp123 last week
plural|both Zorps agreed
hyphen|host mac-zorp-2
underscore|ZORP_TOKEN is set
url|see https://wiki.zorp.io/page
at|ask the team at zorp
EOF

new_repo private-near-miss
w notes.md 'a zor p split and a zoro word'
expect private-near-miss 0 "OK" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"

new_repo private-baselined
w notes.md 'built for ZorpCorp clients'
base notes.md PRIVATE_NAME 1
expect private-baselined 1 "FAIL BASELINE: scripts/public_leak_baseline.tsv:2: PRIVATE_NAME is never baselined" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
ARGS="--update-baseline" expect private-update 0 "baseline rewritten, 0 entr" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
if grep -qi orp "$REPO/scripts/public_leak_baseline.tsv"; then echo "FAIL private-no-plaintext: name in baseline"; fail=1; else echo "ok   private-no-plaintext"; fi
expect private-unlisted 1 "FAIL PRIVATE_NAME: notes.md:1" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
printf 'notes.md\t%s\t1\tdeprecated alias (#1)\n' "$TOK" >"$REPO/scripts/public_leak_private_allowlist.tsv"
expect private-allowlisted 0 "OK" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
# #11535: the row names one alias; another name in that file, or the alias elsewhere, still fails.
w notes.md 'built for ZorpCorp clients' 'the zorpinc account'
expect private-allow-other-token 1 "FAIL PRIVATE_NAME: notes.md:2" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
w notes.md 'built for ZorpCorp clients'
w other.md 'built for ZorpCorp clients'
expect private-allow-other-path 1 "FAIL PRIVATE_NAME: other.md:1" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
git -C "$REPO" rm -q -f other.md
# #11535: a row's count caps its hits, shrink-only like the baseline.
w notes.md 'built for ZorpCorp clients' 'ZorpCorp again'
expect private-allow-count-grew 1 "FAIL PRIVATE_NAME: notes.md: 2 allowlisted hit(s)" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
# #11535: a run holding two nested names (zorp inside zorpcorp) is one hit.
printf 'zorp\nzorpcorp\n' >"$TMP_ROOT/nested.txt"
w notes.md 'built for ZorpCorp clients'
expect private-allow-nested-names 0 "OK" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$TMP_ROOT/nested.txt"
w notes.md 'built for ZorpCorp clients' 'ZorpCorp again'
printf 'notes.md\t%s\t3\tdeprecated alias (#1)\n' "$TOK" >"$REPO/scripts/public_leak_private_allowlist.tsv"
expect private-allow-count-shrank 0 "1 baseline count(s) can shrink" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
printf 'notes.md\t%s\t2\tdeprecated alias (#1)\n' "$TOK" "$TOK" >"$REPO/scripts/public_leak_private_allowlist.tsv"
expect private-allow-duplicate 1 "FAIL ALLOWLIST: scripts/public_leak_private_allowlist.tsv:2: duplicate" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
w notes.md 'built for ZorpCorp clients'
printf 'doc.md\t%s\t1\tlegacy placeholder (#1)\n' "$TOK" >"$REPO/scripts/public_leak_private_allowlist.tsv"
expect private-allow-stale 1 "FAIL STALE_ALLOWLIST: doc.md" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
NOTES_DIGEST="sha256:$(printf %s notes.md | shasum -a 256 | cut -d' ' -f1)"
printf '%s\t%s\t1\tlegacy placeholder (#1)\n' "$NOTES_DIGEST" "$TOK" >"$REPO/scripts/public_leak_private_allowlist.tsv"
expect private-allow-digest 0 "OK" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
DOC_DIGEST="sha256:$(printf %s doc.md | shasum -a 256 | cut -d' ' -f1)"
printf '%s\t%s\t1\tlegacy placeholder (#1)\n' "$DOC_DIGEST" "$TOK" >"$REPO/scripts/public_leak_private_allowlist.tsv"
expect private-allow-digest-stale 1 "FAIL STALE_ALLOWLIST: $DOC_DIGEST" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
printf 'notes.md\t%s\t1\tno issue pointer\n' "$TOK" >"$REPO/scripts/public_leak_private_allowlist.tsv"
expect private-allow-reason 1 "FAIL ALLOWLIST: scripts/public_leak_private_allowlist.tsv:1" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"

new_repo private-absent
w notes.md 'built for ZorpCorp clients'
# #12444: unset outside CI runs, but says the lane did not run on the result line.
expect private-unset-local 0 "OK; PRIVATE_NAME lane NOT RUN"
# #12444: a names file that is set but cannot be read fails, outside CI too.
printf '\n' >"$TMP_ROOT/empty.txt"
expect private-absent-local 1 "FAIL PATTERNS: PUBLIC_LEAK_PRIVATE_NAMES_FILE names no readable file" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$TMP_ROOT/none.txt"
result result-line-early-fail "public-leaks: scanned=- given=0 excluded=- baselined=- private_names=NOT_RUN result=FAIL"
# #12444: strict mode (env or flag) turns an unset names variable into a failure, for pre-push.
expect private-strict-unset 1 "FAIL PATTERNS: PUBLIC_LEAK_PRIVATE_NAMES_FILE is unset and strict mode requires the PRIVATE_NAME lane" PUBLIC_LEAK_REQUIRE_PRIVATE_NAMES=1
ARGS="--require-private-names" expect private-strict-flag-unset 1 "FAIL PATTERNS: PUBLIC_LEAK_PRIVATE_NAMES_FILE is unset and strict mode requires the PRIVATE_NAME lane"
w notes.md 'a clean note'
expect private-strict-good 0 "OK" PUBLIC_LEAK_REQUIRE_PRIVATE_NAMES=1 PUBLIC_LEAK_PRIVATE_NAMES_FILE="$NAMES"
result result-line-strict-run "public-leaks: scanned=2 given=0 excluded=0 baselined=0 private_names=RUN result=OK"
# #12444: the strict variable takes only 1 or 0; anything else is a usage failure.
for v in true yes; do
  expect "private-strict-env-$v" 1 "FAIL USAGE: PUBLIC_LEAK_REQUIRE_PRIVATE_NAMES must be 1 or 0" PUBLIC_LEAK_REQUIRE_PRIVATE_NAMES=$v
  result "result-line-strict-env-$v" "public-leaks: scanned=- given=0 excluded=- baselined=- private_names=NOT_RUN result=FAIL"
done
expect private-strict-env-0 0 "private_names=NOT_RUN result=OK" PUBLIC_LEAK_REQUIRE_PRIVATE_NAMES=0
expect private-dir-local 1 "FAIL PATTERNS: PUBLIC_LEAK_PRIVATE_NAMES_FILE names no readable file" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$TMP_ROOT"
printf '\xff\xfe\n' >"$TMP_ROOT/bad.txt"
expect private-unreadable-local 1 "FAIL PATTERNS: PUBLIC_LEAK_PRIVATE_NAMES_FILE could not be read" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$TMP_ROOT/bad.txt"
expect private-empty-local 1 "FAIL PATTERNS: PUBLIC_LEAK_PRIVATE_NAMES_FILE holds no name" PUBLIC_LEAK_PRIVATE_NAMES_FILE="$TMP_ROOT/empty.txt"
expect private-absent-ci 1 "FAIL PATTERNS: PUBLIC_LEAK_PRIVATE_NAMES_FILE is absent or empty in CI" CI=true
expect private-empty-ci 1 "is absent or empty in CI" GITHUB_ACTIONS=true PUBLIC_LEAK_PRIVATE_NAMES_FILE="$TMP_ROOT/empty.txt"

new_repo update-baseline
w notes.md "$HOST_LINE" "mail jdoe@${J}corp.io"
ARGS="--update-baseline" expect update-baseline-write 0 "baseline rewritten, 2 entr"
expect update-baseline-run 0 "2 baselined hit(s) — OK"

# #12444: the library refuses a direct run instead of passing with 0 files scanned.
set +e
LAST="$(cd "$REPO" && python3 scripts/public_leaks.py notes.md 2>&1)"
rc=$?
set -e
if [[ "$rc" != 2 || "$LAST" != *"run: python3 scripts/check_content.py public-leaks"* ]]; then
  echo "FAIL direct-run-refused: exit $rc (want 2), output lacks the check_content.py public-leaks command:"
  printf '%s\n' "$LAST" | sed 's/^/    /'
  fail=1
else
  echo "ok   direct-run-refused"
fi
result result-line-direct-run "public-leaks: scanned=- given=1 excluded=- baselined=- private_names=NOT_RUN result=FAIL"

exit "$fail"
