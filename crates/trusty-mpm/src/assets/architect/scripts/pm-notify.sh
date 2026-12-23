#!/usr/bin/env bash
# pm-notify.sh - a PM queues a message for the Architect (D10).
# #13477: an exec shim; `trusty-architect-inbox pm-notify` holds the logic. Argv, output and exit code are the binary's.
# Exit 0 + "queued-local <id>: ... delivery unconfirmed": appended and read back, not yet acked; do not
# resend (`trusty-architect-inbox receipt <id>` exits 0 once acked, 3 until then). Exit 2: nothing appended (#10723),
# which includes a missing binary.
# Usage: pm-notify.sh --kind decision|blocker|head|done|ack|progress|fyi --session S
#        [--pr N --head SHA --urgent [prod]] "text"
# Decision, blocker, head and done wake the Architect. Ack, progress and fyi wait for the digest.
# A PM runs this from its own project, so with neither ARCHITECT_INBOX_DIR nor SUPERVISOR_INBOX_DIR set the
# inbox is this checkout's inbox/. The binary is `trusty-architect-inbox` on PATH.
if [ -z "${ARCHITECT_INBOX_DIR:-}" ] && [ -z "${SUPERVISOR_INBOX_DIR:-}" ]; then
  ARCHITECT_INBOX_DIR="$(cd "$(dirname "$0")/.." && pwd)/inbox"
  export ARCHITECT_INBOX_DIR
fi
if ! command -v trusty-architect-inbox >/dev/null 2>&1; then
  echo "pm-notify.sh: trusty-architect-inbox not found on PATH; not queued" >&2
  exit 2
fi
exec trusty-architect-inbox pm-notify "$@"
