#!/usr/bin/env bash
# Test helper: the trusty-search tests with both trial switches on (#14194).
#
# Why: `evo` refuses TRUSTY_* names on its command line, and the allowed way is
#   a committed script. This run does not replace the suite without the switches.
# What: sets TRUSTY_LEXICAL_ENGINE=tantivy and TRUSTY_SESSION_WARM=on for the one
#   cargo test command only, prints the settings at the start and the end, and
#   exits with cargo's code. Further arguments are test name filters.
#     --build-only   compile the tests, run none
#     --no-watcher   also TRUSTY_DISABLE_WATCHER=1 (the 5264 control)
# Use: scripts/evo --env SKIP_UI_BUILD=1 job \
#        crates/trusty-search/scripts/test_both_switches_14194.sh [option] [filter...]
set -u

settings=(TRUSTY_LEXICAL_ENGINE=tantivy TRUSTY_SESSION_WARM=on)
build=()
while [ $# -gt 0 ]; do
  case $1 in
    --build-only) build=(--no-run) ;;
    --no-watcher) settings+=(TRUSTY_DISABLE_WATCHER=1) ;;
    -*) echo "unknown option $1" >&2; exit 2 ;;
    *) break ;;
  esac
  shift
done

echo "settings: ${settings[*]}"
env "${settings[@]}" cargo +1.99.0 test -j 8 -p trusty-search --no-fail-fast \
  ${build[@]+"${build[@]}"} -- --test-threads=8 "$@"
rc=$?
echo "END rc=$rc settings: ${settings[*]}${build[*]:+ (build only)}"
exit "$rc"
