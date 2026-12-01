#!/usr/bin/env bash
#
# sandbox_sweep.sh — find and stop the processes a sandbox launcher's children
# spawned (#12423). Sourced, never run.
#
# Why: launchers stop the children they recorded by pid, but those children
#   start helpers (search, memory, analyze, the embedder) that are never
#   recorded and outlive them, holding files under the sandbox dir (#12423).
# What: the caller sets SBX_ME (its stderr prefix) and calls
#     sbx_descendants PID...    every descendant of PID..., from one ps table
#     sbx_held_under DIR        pids of this user holding a cwd, an open file
#                               or a bound unix socket at DIR or below
#     sbx_sweep DIR TRACKED     stop the sandbox's leftovers, see below
#   sbx_sweep signals a process only when it holds DIR and is an orphan
#   (ppid 1: a helper whose parent exited or detached) or a descendant of
#   one, or when its pid is in TRACKED, a list the caller took from its own
#   children's tree before it stopped them. A holder that is neither, such as a shell cd'd into DIR, is
#   named on stderr and left running. Each pid is printed with its command,
#   and the held path when there is one, before any signal: TERM, 3 s, KILL,
#   2 s. Returns 1 when a holder is left, or when the probe cannot run.
#   Probe: /proc and /proc/net/unix on Linux, /usr/sbin/lsof on macOS;
#   SANDBOX_LSOF (selftest only) forces lsof with that binary, SANDBOX_PROC
#   (selftest only) moves the Linux probe off /proc. A probe that cannot run
#   returns 1 naming the check; it never reads as "nothing held" (#10922).
# Test: scripts/sandbox_secrets_console_selftest.sh (stop-grandchild,
#   stop-orphan, stop-foreign); scripts/sandbox_daemon_selftest.sh
#   (teardown-survivor, teardown-socket-survivor, teardown-probe-failed).
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

SBX_ME="${SBX_ME:-sandbox}"

# sbx_descendants PID...: every descendant of the given pids.
sbx_descendants() {
  local table frontier next all="" pid ppid
  table="$(ps -A -o pid= -o ppid= 2>/dev/null || true)"
  frontier=" $* "
  while [ -n "${frontier// /}" ]; do
    next=""
    while read -r pid ppid; do
      case "$frontier" in *" $ppid "*) next="$next $pid" ;; esac
    done <<< "$table"
    all="$all$next"
    frontier=" $next "
  done
  echo "$all"
}

# sbx_held_pairs DIR: "pid<TAB>path" for each hold at DIR or below.
sbx_held_pairs() {
  local lsof="${SANDBOX_LSOF:-}" proc="${SANDBOX_PROC:-/proc}" raw inodes uid
  uid="$(id -u)"
  if [ -z "$lsof" ] && [ -d "$proc/self/fd" ]; then
    # Linux: /proc/<pid>/{cwd,fd/*}, plus /proc/net/unix for socket paths.
    [ -r "$proc/net/unix" ] || { echo "$SBX_ME: survivor check failed: $proc/net/unix is not readable" >&2; return 1; }
    command -v find >/dev/null 2>&1 || { echo "$SBX_ME: survivor check failed: no find for $proc" >&2; return 1; }
    # #10922: prove find can read and print links under $proc before trusting
    # its output; a find without -printf, or one denied $proc/self, would
    # otherwise read as "nothing held".
    [ -n "$(find "$proc/self/cwd" -maxdepth 0 -printf '%l' 2>/dev/null)" ] \
      && [ -n "$(find "$proc/self/fd" -mindepth 1 -maxdepth 1 -printf '%l' 2>/dev/null)" ] \
      || { echo "$SBX_ME: survivor check failed: find cannot list $proc/<pid>/cwd and fd links" >&2; return 1; }
    inodes=" $(awk -v d="$1" 'NR > 1 && ($8 == d || index($8, d "/") == 1) { printf "%s ", $7 }' "$proc/net/unix") "
    # find exits non-zero when a pid vanishes mid-walk; that is not a failure.
    { find "$proc"/[0-9]*/cwd -maxdepth 0 -user "$uid" -printf '%p\t%l\n' 2>/dev/null || true
      find "$proc"/[0-9]*/fd -mindepth 1 -maxdepth 1 -user "$uid" -printf '%p\t%l\n' 2>/dev/null || true
    } | awk -F '\t' -v d="$1" -v inodes="$inodes" '{
        pid = $1; sub(/\/(cwd|fd\/[^\/]*)$/, "", pid); sub(/.*\//, "", pid); t = $2
        if (t == d || index(t, d "/") == 1) print pid "\t" t
        else if (t ~ /^socket:\[/ && index(inodes, " " substr(t, 9, length(t) - 9) " ")) print pid "\t" t
      }' | sort -u
    return 0
  fi
  [ -n "$lsof" ] || [ "$(uname -s)" != Darwin ] || lsof=/usr/sbin/lsof
  [ -n "$lsof" ] || { echo "$SBX_ME: survivor check failed: no /proc and no lsof probe on $(uname -s)" >&2; return 1; }
  [ -x "$lsof" ] || { echo "$SBX_ME: survivor check failed: $lsof is missing or not executable" >&2; return 1; }
  # -n -P: no host or port lookups (36 s against 0.4 s on a measured Mac).
  raw="$("$lsof" -w -n -P -u "$uid" -Fpn 2>/dev/null)" || { echo "$SBX_ME: survivor check failed: $lsof exited $?" >&2; return 1; }
  printf '%s\n' "$raw" | awk -v d="$1" '/^p/ { p = substr($0, 2) }
    /^n/ { n = substr($0, 2); if (n == d || index(n, d "/") == 1) print p "\t" n }' | sort -u
}

# sbx_held_under DIR: the distinct pids sbx_held_pairs names.
sbx_held_under() {
  local pairs
  pairs="$(sbx_held_pairs "$1")" || return 1
  [ -z "$pairs" ] || printf '%s\n' "$pairs" | cut -f1 | sort -u
}

# sbx_sweep DIR TRACKED: see the file header.
sbx_sweep() {
  local dir="$1" tracked=" $2 " pairs pid path ppid targets="" orphans="" foreign="" i live=""
  pairs="$(sbx_held_pairs "$dir")" || return 1
  # TRACKED first: a descendant need not hold DIR to belong to the sandbox.
  for pid in $tracked; do
    case "$pid" in ''|*[!0-9]*) continue ;; esac
    if [ "$pid" -le 1 ] || [ "$pid" = "$$" ] || ! kill -0 "$pid" 2>/dev/null; then continue; fi
    echo "$SBX_ME: stopping helper pid $pid: $(ps -ww -p "$pid" -o command= 2>/dev/null || true)" >&2
    targets="$targets $pid "
  done
  while IFS="$(printf '\t')" read -r pid path; do
    case "$pid" in ''|*[!0-9]*) continue ;; esac
    [ "$pid" != "$$" ] || continue
    case "$targets$orphans" in *" $pid "*) continue ;; esac
    ppid="$(ps -p "$pid" -o ppid= 2>/dev/null | tr -d ' ')"
    [ "$ppid" = 1 ] || continue
    echo "$SBX_ME: stopping orphan pid $pid holding $path: $(ps -ww -p "$pid" -o command= 2>/dev/null || true)" >&2
    orphans="$orphans $pid "
  done <<< "$pairs"
  # An orphan's own children (the embedder under trusty-search) are its
  # helpers too, whatever their ppid.
  # shellcheck disable=SC2086  # $orphans is a word list of pids
  [ -z "${orphans// /}" ] || for pid in $(sbx_descendants $orphans); do
    case "$targets$orphans" in *" $pid "*) continue ;; esac
    [ "$pid" != "$$" ] || continue
    echo "$SBX_ME: stopping helper pid $pid: $(ps -ww -p "$pid" -o command= 2>/dev/null || true)" >&2
    orphans="$orphans $pid "
  done
  targets="$targets$orphans"
  # Every other holder belongs to someone else: named, never signalled.
  while IFS="$(printf '\t')" read -r pid path; do
    case "$pid" in ''|*[!0-9]*) continue ;; esac
    [ "$pid" != "$$" ] || continue
    case "$targets $foreign " in *" $pid "*) continue ;; esac
    foreign="$foreign $pid"
  done <<< "$pairs"
  for pid in $targets; do kill -TERM "$pid" 2>/dev/null || true; done
  for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17; do
    live=""
    for pid in $targets; do kill -0 "$pid" 2>/dev/null && live="$live $pid"; done
    [ -n "$live" ] || break
    [ "$i" -ne 17 ] || break
    [ "$i" -ne 10 ] || for pid in $live; do kill -KILL "$pid" 2>/dev/null || true; done
    sleep 0.3
  done
  if [ -n "${foreign// /}" ]; then
    echo "$SBX_ME: not signalled, holds $dir but is no orphan or helper of this sandbox:$foreign" >&2
  fi
  if [ -n "${live// /}" ]; then
    echo "$SBX_ME: still alive after TERM and KILL:$live" >&2
  fi
  [ -z "${foreign// /}" ] && [ -z "${live// /}" ]
}
