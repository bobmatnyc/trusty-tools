#!/usr/bin/env bash
#
# sandbox_sweep.sh — find and stop the processes a sandbox launcher's children
# spawned (#12423). Sourced, never run.
#
# Why: launchers stop the children they recorded by pid, but those children
#   start helpers (search, memory, analyze, the embedder) that are never
#   recorded and outlive them, holding files under the sandbox dir (#12423).
# What: the caller sets SBX_ME (its stderr prefix) and calls
#     sbx_broad DIR             0, naming why, when DIR is too broad to be a
#                               sandbox: see "Guard" below
#     sbx_mark DIR NAME         write the marker that proves DIR is a sandbox
#                               launcher NAME created
#     sbx_marked DIR NAME       0 when that marker is there
#     sbx_descendants PID...    every descendant of PID..., from one ps table
#     sbx_stamped PID...        each live PID as pid@<start time>
#     sbx_held_under DIR        pids of this user holding a cwd, an open file
#                               or a bound unix socket at DIR or below
#     sbx_sweep DIR TRACKED NAME  stop the sandbox's leftovers, see below
#   Guard (#12423 critic round): sbx_sweep runs only on a DIR that is not
#   broad and carries NAME's marker; otherwise it returns 1 and signals
#   nothing. Broad: empty, not absolute, /, the real home (password
#   database) or any ancestor of it, $TMPDIR itself, and the system roots
#   listed in sbx_broad. On macOS every launchd child has ppid 1, so ppid 1
#   alone never proves a process is the sandbox's.
#   Ownership: sbx_sweep signals a process when its pid@start is in TRACKED
#   (the caller took it from its own children's tree before stopping them),
#   or when it is an orphan (ppid 1) that holds a cwd, file or socket under
#   DIR/home or DIR/data, the HOME and TRUSTY_DATA_DIR_OVERRIDE the launcher
#   gave its children, which no foreign process uses, or when it descends
#   from such an orphan. Any other holder of DIR, such as a shell cd'd into
#   it, is named on stderr and never signalled. Before each TERM and KILL the
#   pid's start time is checked against the one recorded, so a reused pid is
#   skipped. Each pid is printed with its command, and the held path when
#   there is one, before any signal: TERM, 3 s, KILL, 2 s. Returns 1 when a
#   holder is left, or when the probe cannot run.
#   Probe: /proc and /proc/net/unix on Linux, /usr/sbin/lsof on macOS;
#   SANDBOX_LSOF (selftest only) forces lsof with that binary, SANDBOX_PROC
#   (selftest only) moves the Linux probe off /proc. A probe that cannot run
#   returns 1 naming the check; it never reads as "nothing held" (#10922).
# Test: scripts/sandbox_secrets_console_selftest.sh (stop-grandchild,
#   stop-orphan, stop-foreign, stop-broad, stop-probe-failed);
#   scripts/sandbox_daemon_selftest.sh (teardown-survivor,
#   teardown-socket-survivor, teardown-probe-failed, dir-broad).
# Portability: bash 3.2 (macOS) and bash 5 (Linux).

SBX_ME="${SBX_ME:-sandbox}"
SBX_MARKER=".trusty-sandbox"

# sbx_phys DIR: the physical path of an existing directory; empty otherwise.
sbx_phys() { (cd "$1" 2>/dev/null && pwd -P) || true; }

# sbx_broad DIR: see the file header. Echoes the reason when broad.
sbx_broad() {
  local d="$1" home h tmp
  case "$d" in '') echo "the sandbox dir is empty"; return 0 ;; /*) ;; *) echo "$d is not absolute"; return 0 ;; esac
  case "$d" in
    /|/tmp|/private|/private/tmp|/var|/var/tmp|/private/var|/private/var/tmp|/private/var/folders|/var/folders|/usr|/opt|/etc|/private/etc|/System|/Library|/Applications|/Users|/Volumes|/home|/root|/srv|/mnt|/media|/run)
      echo "$d is a system directory"; return 0 ;;
  esac
  case "$(uname -s)" in
    Darwin) home="$(dscl . -read "/Users/$(id -un)" NFSHomeDirectory 2>/dev/null | sed -n 's/^NFSHomeDirectory: //p')" ;;
    *) home="$(getent passwd "$(id -u)" 2>/dev/null | cut -d: -f6)" ;;
  esac
  [ -n "$home" ] || { echo "the password database names no home, so $d cannot be proven apart from it"; return 0; }
  for h in "$home" "$(sbx_phys "$home")"; do
    [ -n "$h" ] || continue
    case "$h/" in "$d/"*) echo "$d is the real home or an ancestor of it"; return 0 ;; esac
  done
  if [ -n "${TMPDIR:-}" ]; then
    tmp="$(sbx_phys "$TMPDIR")"
    [ -z "$tmp" ] || [ "$tmp" != "$d" ] || { echo "$d is \$TMPDIR itself"; return 0; }
  fi
  return 1
}

# sbx_mark DIR NAME: write DIR's marker; 1 when it cannot.
sbx_mark() {
  [ ! -L "$1/$SBX_MARKER" ] || return 1
  printf '%s\n' "$2" > "$1/$SBX_MARKER"
}

# sbx_marked DIR NAME: 0 when DIR holds a regular, unlinked marker naming NAME.
sbx_marked() {
  local got=""
  [ -f "$1/$SBX_MARKER" ] && [ ! -L "$1/$SBX_MARKER" ] || return 1
  read -r got < "$1/$SBX_MARKER" || true
  [ "$got" = "$2" ]
}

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

# sbx_start PID: the process start time without spaces; empty when gone.
sbx_start() { ps -p "$1" -o lstart= 2>/dev/null | tr -d ' ' || true; }

# sbx_stamped PID...: each live PID as pid@<start>, for a later reuse check.
sbx_stamped() {
  local pid st out=""
  for pid in "$@"; do
    st="$(sbx_start "$pid")"
    [ -z "$st" ] || out="$out $pid@$st"
  done
  echo "$out"
}

# sbx_same TOKEN: 0 while pid@start in TOKEN is still that same process.
sbx_same() {
  local st
  st="$(sbx_start "${1%%@*}")"
  [ -n "$st" ] && [ "$st" = "${1#*@}" ]
}

# sbx_held_pairs DIR: "pid<TAB>path" for each hold at DIR or below.
sbx_held_pairs() {
  local lsof="${SANDBOX_LSOF:-}" proc="${SANDBOX_PROC:-/proc}" raw uid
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
    # find exits non-zero when a pid vanishes mid-walk; that is not a failure.
    # #12423: a socket hold reports the socket's bound path, not its inode,
    # so the ownership rule can read it.
    { find "$proc"/[0-9]*/cwd -maxdepth 0 -user "$uid" -printf '%p\t%l\n' 2>/dev/null || true
      find "$proc"/[0-9]*/fd -mindepth 1 -maxdepth 1 -user "$uid" -printf '%p\t%l\n' 2>/dev/null || true
    } | sbx_proc_awk "$1" "$proc/net/unix" | sort -u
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

# sbx_proc_awk DIR UNIX: "pid<TAB>path" from "<proc>/<pid>/(cwd|fd/N)<TAB>
# target" lines on stdin; UNIX is /proc/net/unix (inode in $7, path in $8).
sbx_proc_awk() {
  awk -v d="$1" '
    FNR == NR { if (FNR > 1 && ($8 == d || index($8, d "/") == 1)) sock[$7] = $8; next }
    { split($0, f, "\t"); pid = f[1]; t = f[2]
      sub(/\/(cwd|fd\/[^\/]*)$/, "", pid); sub(/.*\//, "", pid)
      if (t == d || index(t, d "/") == 1) print pid "\t" t
      else if (t ~ /^socket:\[/) { ino = substr(t, 9, length(t) - 9); if (ino in sock) print pid "\t" sock[ino] } }
  ' "$2" -
}

# sbx_held_under DIR: the distinct pids sbx_held_pairs names.
sbx_held_under() {
  local pairs
  pairs="$(sbx_held_pairs "$1")" || return 1
  [ -z "$pairs" ] || printf '%s\n' "$pairs" | cut -f1 | sort -u
}

# sbx_ours DIR PATH: 0 when PATH is DIR/home or DIR/data, or below either.
sbx_ours() {
  case "$2" in "$1/home"|"$1/home/"*|"$1/data"|"$1/data/"*) return 0 ;; *) return 1 ;; esac
}

# sbx_sweep DIR TRACKED NAME: see the file header.
sbx_sweep() {
  local dir="$1" tracked="$2" name="$3" why pairs tok pid path ppid targets="" orphans="" foreign="" i live=""
  # #12423: guard first; nothing is probed or signalled outside a marked sandbox.
  if why="$(sbx_broad "$dir")"; then
    echo "$SBX_ME: refused to sweep: $why; nothing signalled" >&2
    return 1
  fi
  if ! sbx_marked "$dir" "$name"; then
    echo "$SBX_ME: refused to sweep: $dir has no $SBX_MARKER marker from $name; nothing signalled" >&2
    return 1
  fi
  pairs="$(sbx_held_pairs "$dir")" || return 1
  # TRACKED first: a descendant need not hold DIR to belong to the sandbox.
  for tok in $tracked; do
    pid="${tok%%@*}"
    case "$pid" in ''|*[!0-9]*) continue ;; esac
    if [ "$pid" -le 1 ] || [ "$pid" = "$$" ] || ! sbx_same "$tok"; then continue; fi
    echo "$SBX_ME: stopping helper pid $pid: $(ps -ww -p "$pid" -o command= 2>/dev/null || true)" >&2
    targets="$targets $tok "
  done
  # #12423: an orphan is ours only when it holds DIR/home or DIR/data.
  while IFS="$(printf '\t')" read -r pid path; do
    case "$pid" in ''|*[!0-9]*) continue ;; esac
    [ "$pid" != "$$" ] || continue
    case "$targets$orphans" in *" $pid@"*) continue ;; esac
    sbx_ours "$dir" "$path" || continue
    ppid="$(ps -p "$pid" -o ppid= 2>/dev/null | tr -d ' ')"
    [ "$ppid" = 1 ] || continue
    tok="$(sbx_stamped "$pid")"
    [ -n "${tok// /}" ] || continue
    echo "$SBX_ME: stopping orphan pid $pid holding $path: $(ps -ww -p "$pid" -o command= 2>/dev/null || true)" >&2
    orphans="$orphans$tok "
  done <<< "$pairs"
  # An orphan's own children (the embedder under trusty-search) are its
  # helpers too, whatever their ppid.
  local opids=""
  for tok in $orphans; do opids="$opids ${tok%%@*}"; done
  # shellcheck disable=SC2086  # $opids is a word list of pids
  [ -z "${opids// /}" ] || for pid in $(sbx_descendants $opids); do
    case "$targets$orphans" in *" $pid@"*) continue ;; esac
    [ "$pid" != "$$" ] || continue
    tok="$(sbx_stamped "$pid")"
    [ -n "${tok// /}" ] || continue
    echo "$SBX_ME: stopping helper pid $pid: $(ps -ww -p "$pid" -o command= 2>/dev/null || true)" >&2
    orphans="$orphans$tok "
  done
  targets="$targets$orphans"
  # Every other holder belongs to someone else: named, never signalled.
  while IFS="$(printf '\t')" read -r pid path; do
    case "$pid" in ''|*[!0-9]*) continue ;; esac
    [ "$pid" != "$$" ] || continue
    case "$targets" in *" $pid@"*) continue ;; esac
    case " $foreign " in *" $pid "*) continue ;; esac
    foreign="$foreign $pid"
  done <<< "$pairs"
  for tok in $targets; do sbx_same "$tok" && kill -TERM "${tok%%@*}" 2>/dev/null || true; done
  for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17; do
    live=""
    for tok in $targets; do sbx_same "$tok" && live="$live $tok"; done
    [ -n "$live" ] || break
    [ "$i" -ne 17 ] || break
    [ "$i" -ne 10 ] || for tok in $live; do sbx_same "$tok" && kill -KILL "${tok%%@*}" 2>/dev/null || true; done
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
