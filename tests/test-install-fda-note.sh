#!/usr/bin/env bash
# tests/test-install-fda-note.sh — source-only checks on install.sh's macOS
# Full Disk Access (FDA) note (#12587).
#
# Why: install.sh printed an FDA box on every macOS run, told the user to
# remove and re-add each daemon binary, and linked CLAUDE.md, which has no FDA
# text. trusty-search needs FDA only for index roots on external or network
# volumes.
#
# What: reads install.sh as text and sources it with
# TRUSTY_INSTALL_SOURCE_ONLY=1 (no network, no `main`), asserting:
# - no FDA box, grant step or remove/re-add text
# - every printed FDA mention is one sentence carrying the external-volume
#   condition, and there is exactly one
# - no "read other apps' files" reason
# - FDA_DOCS_URL resolves to the release-workflow FDA section, and that
#   heading exists in docs/reference/release-workflow.md
# #13997: INSTALL_SH_SHELL names the shell that sources install.sh (default
# bash); CI runs this file once with bash and once with dash.
#
# Test: This file *is* the test. Run with: tests/test-install-fda-note.sh

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
INSTALL_SH="$REPO_ROOT/install.sh"
RELEASE_DOC="$REPO_ROOT/docs/reference/release-workflow.md"
FDA_ANCHOR="one-time-fda-grant-after-first-signed-install"
SH_UNDER_TEST="${INSTALL_SH_SHELL:-bash}"
if ! command -v "$SH_UNDER_TEST" >/dev/null 2>&1; then
    echo "error: INSTALL_SH_SHELL '$SH_UNDER_TEST' is not on PATH" >&2
    exit 2
fi

PASS=0
FAIL=0

assert_eq() {
    local actual="$1" expected="$2" desc="$3"
    if [[ "$actual" == "$expected" ]]; then
        echo "  PASS: $desc"
        PASS=$((PASS + 1))
    else
        echo "  FAIL: $desc"
        echo "    expected: $expected"
        echo "    actual:   $actual"
        FAIL=$((FAIL + 1))
    fi
}

# count_fixed <file> <needle> — lines containing needle (0 when none).
count_fixed() {
    local n
    n=$(grep -cF -- "$2" "$1" 2>/dev/null) || true
    echo "${n:-0}"
}

echo "test_install_sh_has_no_unconditional_fda_box"
assert_eq "$(count_fixed "$INSTALL_SH" "re-add")" "0" "no re-add instruction"
assert_eq "$(count_fixed "$INSTALL_SH" "Remove and re-add")" "0" "no remove-and-re-add step"
assert_eq "$(count_fixed "$INSTALL_SH" "Daemons need Full Disk Access")" "0" "no unconditional daemon FDA claim"
assert_eq "$(count_fixed "$INSTALL_SH" "Privacy & Security -> Full Disk Access")" "0" "no grant step"
assert_eq "$(count_fixed "$INSTALL_SH" "read other apps' files")" "0" "no 'read other apps' files' reason"

echo "test_install_sh_prints_one_conditional_fda_sentence"
# Printed text only: `say` lines that mention Full Disk Access.
said=$(grep -E '^[[:space:]]*say ' "$INSTALL_SH" | grep -F "Full Disk Access")
said_count=$(printf '%s\n' "$said" | grep -c . || true)
assert_eq "$said_count" "1" "exactly one printed FDA sentence"
cond=$(printf '%s\n' "$said" | grep -cF "only for index roots on external or network volumes" || true)
assert_eq "$cond" "1" "the FDA sentence states the external-volume condition"

echo "test_fda_docs_url_targets_release_workflow_anchor"
# shellcheck disable=SC2016  # $1 and $FDA_DOCS_URL expand in the child shell
url=$(TRUSTY_INSTALL_SOURCE_ONLY=1 "$SH_UNDER_TEST" -c '. "$1" >/dev/null 2>&1; printf "%s" "$FDA_DOCS_URL"' _ "$INSTALL_SH")
case "$url" in
    */blob/main/docs/reference/release-workflow.md#"$FDA_ANCHOR") ok=yes ;;
    *) ok=no ;;
esac
assert_eq "$ok" "yes" "FDA_DOCS_URL=$url points at the release-workflow FDA section"
# GitHub's slug of "One-Time FDA Grant (after first signed install)".
heading=$(grep -ciE '^#+ one-time fda grant \(after first signed install\)[[:space:]]*$' "$RELEASE_DOC" || true)
assert_eq "$heading" "1" "release-workflow.md carries the anchored heading"

echo ""
echo "passed: $PASS, failed: $FAIL"
[[ "$FAIL" -eq 0 ]] || exit 1
exit 0
