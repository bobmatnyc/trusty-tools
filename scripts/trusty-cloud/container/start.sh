#!/bin/sh
# #14140: entrypoint of the trusty-cloud node image (/opt/trusty-cloud/start.sh).
#
# Why: the node must never start tcode where its bash sandbox cannot hold
#   (Landlock ABI < 3), and it must end on its own at the run deadline, even
#   when the Studio has lost the node.
# What: runs /opt/trusty-cloud/landlock-check (one line on stderr). On any
#   non-zero result it exits 78 and starts no process. Otherwise it drops the
#   test-only TRUSTY_CLOUD_FAKE_LANDLOCK_ABI from the environment. With no
#   command it runs `tcode serve --stdio`, and refuses (exit 64, nothing
#   started) unless the driver set TC_DEADLINE_S, a positive integer. When
#   TC_DEADLINE_S is set it execs `timeout -k TC_KILL_GRACE_S TC_DEADLINE_S`
#   (coreutils; grace default 10 s) around the command: SIGTERM at the
#   deadline, SIGKILL after the grace, so the container ends and `--rm`
#   removes it with no Studio action. Without it, an explicit command is
#   exec'd as given (the gate's checks). exec replaces this shell.
# Test: scripts/trusty-cloud/container/gate.sh steps (b), (c), (d) and (i);
#   tests/test_live_fixes.py `ContainerDeadlineTests`.
set -u

if ! /opt/trusty-cloud/landlock-check; then
  exit 78
fi
unset TRUSTY_CLOUD_FAKE_LANDLOCK_ABI

positive() { case "$1" in ''|0*|*[!0-9]*) return 1 ;; esac; }

if [ "$#" -eq 0 ]; then
  if ! positive "${TC_DEADLINE_S:-}"; then
    echo "start: refused: TC_DEADLINE_S (whole seconds > 0) is required to run tcode serve" >&2
    exit 64
  fi
  set -- tcode serve --stdio
fi
if [ -n "${TC_DEADLINE_S+x}" ]; then
  GRACE="${TC_KILL_GRACE_S:-10}"
  if ! positive "$TC_DEADLINE_S" || ! positive "$GRACE"; then
    echo "start: refused: TC_DEADLINE_S and TC_KILL_GRACE_S must be whole seconds > 0" >&2
    exit 64
  fi
  exec timeout -k "$GRACE" "$TC_DEADLINE_S" "$@"
fi
exec "$@"
