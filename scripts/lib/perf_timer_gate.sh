# shellcheck shell=bash
#
# perf_timer_gate.sh - time bounds, process-group kill, tick lock and R3 busy gate
#
# What: bounded_run, group_run, reap_orphan, the tick lock, grouped_run
#   with its TERM forwarding, and the busy-gate probe and verdict.
#   Sourced by scripts/perf_timer.sh after its configuration block; it
#   relies on that block's variables (PERF, STATE, LOCK, limits) and on
#   log() and the clock functions defined there.
# Test: `perf_timer_selftest.sh`

# ---- bounded run ------------------------------------------------------------
# bounded_run LIMIT_S cmd args...: run the command in the foreground (output
# passes through). Past LIMIT_S: SIGTERM to the command and every descendant
# found by walking `ps` parent links from the command's pid (each pid recorded
# with its start time), then, after the grace period, SIGKILL. The KILL set is
# re-derived at KILL time: a pid from the TERM snapshot is signalled only if it
# is still alive with the SAME start time (a reused pid never matches), plus
# the current descendants of those verified pids. The worker root is signalled
# only while it is unreaped (`wait` not yet returned); once reaped its pid is
# never used again. If `ps` fails at KILL time no descendant is KILLed, but an
# unreaped root still is (signal_root needs no `ps`); if `ps` fails at TERM
# time the snapshot is empty and only the root gets TERM.
# Start time has 1 s resolution: a pid reused within the same second as the
# original start would match; the TERM-to-KILL gap is >= 1 s, so it cannot.
# Exit: the command's code, 124 on timeout, 127 if it cannot start.
read -r -d '' BOUNDED_PY <<'PYEOF'
import os, signal, subprocess, sys, time

child = None  # the worker; set by main() (or by a test harness)

def table():
    """pid -> (ppid, lstart) from one `ps` read; None when ps fails."""
    try:
        out = subprocess.run(["ps", "-axo", "pid=,ppid=,lstart="], capture_output=True,
                             text=True, timeout=10).stdout
    except (OSError, subprocess.SubprocessError):
        return None
    tab = {}
    for line in out.splitlines():
        cols = line.split(None, 2)
        if len(cols) == 3 and cols[0].isdigit() and cols[1].isdigit():
            tab[int(cols[0])] = (int(cols[1]), cols[2].strip())
    return tab

def walk(tab, roots):
    kids = {}
    for pid, (ppid, _) in tab.items():
        kids.setdefault(ppid, []).append(pid)
    seen, todo = [], list(roots)
    while todo:
        pid = todo.pop()
        if pid not in seen:
            seen.append(pid)
            todo.extend(kids.get(pid, []))
    return seen

def snapshot():
    """pid -> lstart for the worker's descendants (the root is handled via child)."""
    tab = table()
    if tab is None:
        return {}
    return {p: tab[p][1] for p in walk(tab, [child.pid]) if p in tab and p != child.pid}

def kill_targets(snap):
    """Pids that are still ours right now: same pid AND same start time as at TERM."""
    tab = table()
    if tab is None:
        print("bounded_run: ps failed at KILL time; descendants not killed", file=sys.stderr)
        return []
    live = [p for p, ls in snap.items()
            if p != child.pid and ls and p in tab and tab[p][1] == ls]
    if child.poll() is None:
        live.append(child.pid)
    return [p for p in walk(tab, live) if p != child.pid]

def signal_root(sig):
    if child.poll() is None:  # unreaped: its pid cannot have been reused
        try:
            child.send_signal(sig)
        except ProcessLookupError:
            pass

def send(pids, sig):
    for pid in pids:
        if pid == child.pid:
            continue
        try:
            os.kill(pid, sig)
        except (ProcessLookupError, PermissionError):
            pass

def kill_phase(snap):
    send(kill_targets(snap), signal.SIGKILL)
    signal_root(signal.SIGKILL)

def reap():
    snap = snapshot()
    signal_root(signal.SIGTERM)
    send(snap, signal.SIGTERM)
    try:
        child.wait(timeout=10)
    except subprocess.TimeoutExpired:
        pass
    time.sleep(1)
    kill_phase(snap)
    try:
        child.wait(timeout=5)
    except subprocess.TimeoutExpired:
        pass

def on_term(signum, frame):
    reap()
    sys.exit(143)

def main():
    global child
    limit, argv = int(sys.argv[1]), sys.argv[2:]
    try:
        child = subprocess.Popen(argv)
    except OSError as exc:
        print("bounded_run: cannot start %s: %s" % (argv[0], type(exc).__name__), file=sys.stderr)
        sys.exit(127)
    signal.signal(signal.SIGTERM, on_term)
    try:
        rc = child.wait(timeout=limit)
    except subprocess.TimeoutExpired:
        reap()
        print("bounded_run: %s over %ds; terminated" % (os.path.basename(argv[0]), limit), file=sys.stderr)
        sys.exit(124)
    sys.exit(rc if rc >= 0 else 128 - rc)

if __name__ == "__main__":
    main()
PYEOF
bounded_run() { python3 -I -c "$BOUNDED_PY" "$@"; }

# ---- group run (R3) -----------------------------------------------------------
# group_run LIMIT_S INT_GRACE_S GRACE_S PGID_FILE cmd args...: start the command as the
# leader of a new session and process group (pgid = its pid), record
# "pgid start-time" in PGID_FILE, and wait without reaping (waitid WNOWAIT).
# The leader stays unreaped until every signal has been sent, so its pid, and
# with it the pgid, cannot be reused by another process meanwhile: killpg only
# ever reaches this run's group. On timeout or SIGTERM to the runner: SIGINT
# to the leader only (so Python finally blocks run while the shims it talks to
# are still up), wait up to INT_GRACE_S for the group to empty, TERM the
# group, wait up to GRACE_S, KILL the group. On a normal exit, members still
# in the group get the TERM/KILL part. The child starts with SIGINT at its
# default: a `&` job in a non-interactive bash inherits SIGINT ignored, and
# Python then installs no KeyboardInterrupt handler. A descendant that calls
# setsid itself leaves the group and is not reached (a daemon the shims
# auto-start would; the busy gate requires both daemons up for that reason).
# Exit: the command's code, 124 on timeout, 143 on SIGTERM, 127 if it cannot
# start.
read -r -d '' GROUP_PY <<'PYEOF'
import os, signal, subprocess, sys, time

stop = []

def members(pg):
    """Pids in group pg other than the leader; [] when ps fails (KILL still goes out)."""
    try:
        out = subprocess.run(["ps", "-axo", "pid=,pgid="], capture_output=True,
                             text=True, timeout=10).stdout
    except (OSError, subprocess.SubprocessError):
        return []
    found = []
    for line in out.splitlines():
        cols = line.split()
        if len(cols) == 2 and cols[0].isdigit() and cols[1] == str(pg) and cols[0] != str(pg):
            found.append(int(cols[0]))
    return found

def exited(pid):
    """True once the leader has exited; it is NOT reaped (WNOWAIT)."""
    return os.waitid(os.P_PID, pid, os.WEXITED | os.WNOHANG | os.WNOWAIT) is not None

def killpg(pg, sig):
    try:
        os.killpg(pg, sig)
    except (ProcessLookupError, PermissionError):
        pass

def drained(pg):
    return exited(pg) and not members(pg)

def wait_for(pred, secs, step):
    end = time.monotonic() + secs
    while time.monotonic() < end and not pred():
        time.sleep(step)

def interrupt(pg, int_grace):
    """SIGINT to the unreaped leader (pid cannot be reused), then wait."""
    if not exited(pg):
        try:
            os.kill(pg, signal.SIGINT)
        except ProcessLookupError:
            pass
        wait_for(lambda: drained(pg), int_grace, 0.5)

def sweep(pg, grace):
    killpg(pg, signal.SIGTERM)
    end = time.monotonic() + grace
    while time.monotonic() < end and not (exited(pg) and not members(pg)):
        time.sleep(0.5)
    killpg(pg, signal.SIGKILL)
    end = time.monotonic() + 5
    while time.monotonic() < end and not exited(pg):
        time.sleep(0.2)

def main():
    limit, int_grace, grace = int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])
    pidfile, argv = sys.argv[4], sys.argv[5:]
    signal.signal(signal.SIGTERM, lambda s, f: stop.append(s))
    signal.signal(signal.SIGINT, signal.SIG_DFL)  # inherited by the child; see header
    try:
        child = subprocess.Popen(argv, start_new_session=True)
    except OSError as exc:
        print("group_run: cannot start %s: %s" % (argv[0], type(exc).__name__), file=sys.stderr)
        sys.exit(127)
    pg = child.pid
    try:
        ls = subprocess.run(["ps", "-p", str(pg), "-o", "lstart="], capture_output=True,
                            text=True, timeout=10).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        ls = ""
    with open(pidfile + ".tmp", "w") as f:
        f.write("%d %s\n" % (pg, ls))
    os.replace(pidfile + ".tmp", pidfile)
    end = time.monotonic() + limit
    while not exited(pg) and not stop and time.monotonic() < end:
        time.sleep(0.5)
    finished = exited(pg)
    if not finished or stop:
        interrupt(pg, int_grace)
        sweep(pg, grace)
    elif members(pg):
        print("group_run: members left after exit; sweeping group %d" % pg, file=sys.stderr)
        sweep(pg, grace)
    _, status = os.waitpid(pg, 0)  # reap last: the pgid was ours until here
    try:
        os.remove(pidfile)
    except OSError:
        pass
    if stop:
        sys.exit(143)
    if not finished:
        print("group_run: %s over %ds; group %d terminated" % (os.path.basename(argv[0]), limit, pg),
              file=sys.stderr)
        sys.exit(124)
    rc = os.waitstatus_to_exitcode(status)
    sys.exit(rc if rc >= 0 else 128 - rc)

if __name__ == "__main__":
    main()
PYEOF
group_run() { python3 -I -c "$GROUP_PY" "$@"; }

# Next tick after a runner died without clearing r3.pgid: KILL that group, in
# one signal, only while its leader is alive with the recorded start time
# (pid not reused). A dead leader leaves nothing verifiable, so no signal.
reap_orphan() { # $1 pgid file, $2 routine label
	[ -f "$1" ] || return 0
	read -r o_pg o_ls <"$1"
	rm -f "$1"
	case "$o_pg" in '' | *[!0-9]*) return 0 ;; esac
	if [ -n "$o_ls" ] && [ "$(proc_lstart "$o_pg")" = "$o_ls" ]; then
		log warn "$2 group $o_pg outlived its runner; group KILLed"
		kill -KILL -- "-$o_pg" 2>/dev/null
	else
		log info "$2 pgid file left by a dead runner; leader $o_pg gone, nothing signalled"
	fi
	return 0
}
r3_reap_orphan() { reap_orphan "$R3_PGID_FILE" R3; }

# Log a bounded step's failure: 124 is a timeout, anything else non-zero a failure.
log_bound_rc() { # $1 step, $2 limit_s, $3 rc
	case "$3" in
	0) ;;
	124) log error "$1 timed out after ${2}s; terminated" ;;
	*) log warn "$1 failed rc=$3" ;;
	esac
}
# ---- lock ---------------------------------------------------------------------
# Owner file fields: pid, lstart (process start time), boot seconds, epoch.
write_owner() {
	{
		printf 'pid=%s\n' "$$"
		printf 'lstart=%s\n' "$(proc_lstart "$$")"
		printf 'boot=%s\n' "$(boot_sec)"
		printf 'epoch=%s\n' "$(now_epoch)"
	} >"$LOCK/owner.tmp" && mv "$LOCK/owner.tmp" "$LOCK/owner"
}

owner_field() { sed -n "s/^$1=//p" "$LOCK/owner" 2>/dev/null | head -n 1; }

# Prints the stale reason, or nothing when the lock is held by a live owner.
lock_stale_reason() {
	if [ ! -s "$LOCK/owner" ]; then
		[ -n "$(find "$LOCK" -maxdepth 0 -mmin +2 2>/dev/null)" ] && echo "no owner file"
		return 0
	fi
	o_pid="$(owner_field pid)"
	o_lstart="$(owner_field lstart)"
	o_boot="$(owner_field boot)"
	o_epoch="$(owner_field epoch)"
	if [ "$o_boot" != "$(boot_sec)" ]; then
		echo "from a previous boot"
	elif [ -z "$(proc_lstart "$o_pid")" ]; then
		echo "owner pid $o_pid is gone"
	elif [ "$(proc_lstart "$o_pid")" != "$o_lstart" ]; then
		echo "pid $o_pid was reused (start time differs)"
	elif [ $(($(now_epoch) - ${o_epoch:-0})) -gt "$LOCK_MAX_AGE_S" ]; then
		echo "older than ${LOCK_MAX_AGE_S}s"
	fi
	return 0
}

lock_acquire() {
	if mkdir "$LOCK" 2>/dev/null; then
		write_owner
		return 0
	fi
	reason="$(lock_stale_reason)"
	if [ -n "$reason" ]; then
		log warn "clearing stale tick lock: $reason"
		rm -rf "$LOCK"
		if mkdir "$LOCK" 2>/dev/null; then
			write_owner
			return 0
		fi
	fi
	return 1
}
lock_release() { rm -rf "$LOCK"; }

# TERM trap while R3 runs: launchd may signal bash alone on unload. Forward
# to the runner, which stops the group (INT, TERM, KILL), and wait for it.
# shellcheck disable=SC2329 # invoked by `trap grouped_forward_term TERM`
grouped_forward_term() {
	log warn "SIGTERM forwarded to group runner $g_runner"
	kill -TERM "$g_runner" 2>/dev/null
	# Not a `$? > 128` loop: bash keeps a reaped job's status (143) and spins.
	while kill -0 "$g_runner" 2>/dev/null; do wait "$g_runner"; done
	exit 143
}

# grouped_run LIMIT_S PGID_FILE LOG cmd...: group_run in the background from
# the repo root, output appended to LOG, with the TERM trap forwarding to the
# runner while it is in flight. Sets g_rc (write_status clobbers rc).
grouped_run() {
	g_limit="$1"
	g_pidfile="$2"
	g_log="$3"
	shift 3
	(cd "$REPO" && exec python3 -I -c "$GROUP_PY" "$g_limit" "$R3_INT_GRACE_S" "$R3_GRACE_S" \
		"$g_pidfile" "$@") >>"$g_log" 2>&1 &
	g_runner=$!
	trap grouped_forward_term TERM
	wait "$g_runner"
	# shellcheck disable=SC2034 # read by run_r2b and run_r3
	g_rc=$?
	trap 'exit 143' TERM
}

# Gate inputs as one `key=value ...` line; each command bounded at 10 s, an
# unreadable value printed as `?`.
read -r -d '' PROBE_PY <<'PYEOF'
import re, subprocess

def run(cmd):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, timeout=10).stdout
    except (OSError, subprocess.SubprocessError):
        return ""

def grab(pat, text):
    m = re.search(pat, text, re.M)
    return m.group(1) if m else "?"

la = (run(["sysctl", "-n", "vm.loadavg"]).replace("{", " ").replace("}", " ").split() + ["?", "?"])[:2]
vals = [
    ("ncpu", grab(r"^(\d+)", run(["sysctl", "-n", "hw.logicalcpu"]))),
    ("l1", la[0]), ("l5", la[1]),
    ("free_pct", grab(r"free percentage:\s*(\d+)%", run(["memory_pressure", "-Q"]))),
    ("level", grab(r"^(\d+)", run(["sysctl", "-n", "kern.memorystatus_vm_pressure_level"]))),
    ("power", grab(r"'(AC|Battery|UPS) Power'", run(["pmset", "-g", "ps"]))),
    ("memory_pid", grab(r'"PID" = (\d+);', run(["launchctl", "list", "com.trusty.memory"]))),
    ("search_pid", grab(r'"PID" = (\d+);', run(["launchctl", "list", "com.trusty.search"]))),
]
print(" ".join("%s=%s" % kv for kv in vals))
PYEOF
r3_probe() {
	if { [ "$MODE" = "--dry-run-r3" ] || [ "$MODE" = "--dry-run-r2b" ] || [ "$MODE" = "--dry-run-r2" ]; } &&
		[ -n "${R3_FAKE_PROBE:-}" ]; then
		printf '%s\n' "$R3_FAKE_PROBE"
		return
	fi
	python3 -I -c "$PROBE_PY"
}

# Prints why the machine is busy (empty = idle) for one probe line. Fails
# closed: a missing or non-numeric value is a reason.
r3_busy_reason() {
	printf '%s\n' "$1" | awk -v maxpct="$R3_MAX_LOAD_PCT" -v minfree="$R3_MIN_FREE_PCT" '
	{ for (i = 1; i <= NF; i++) { n = index($i, "="); if (n) v[substr($i, 1, n - 1)] = substr($i, n + 1) } }
	END {
		num = "^[0-9]+([.][0-9]+)?$"; r = ""
		if (v["ncpu"] !~ /^[0-9]+$/ || v["ncpu"] + 0 == 0) r = r " ncpu unreadable;"
		else {
			cap = v["ncpu"] * maxpct / 100
			if (v["l1"] !~ num) r = r " L1 unreadable;"
			else if (v["l1"] + 0 > cap) r = r " L1 " v["l1"] " > " cap ";"
			if (v["l5"] !~ num) r = r " L5 unreadable;"
			else if (v["l5"] + 0 > cap) r = r " L5 " v["l5"] " > " cap ";"
		}
		if (v["free_pct"] !~ /^[0-9]+$/) r = r " free% unreadable;"
		else if (v["free_pct"] + 0 < minfree) r = r " free " v["free_pct"] "% < " minfree "%;"
		if (v["level"] != "1") r = r " pressure level " v["level"] " (1 = normal);"
		if (v["power"] != "AC") r = r " power " v["power"] " (AC required);"
		if (v["memory_pid"] !~ /^[0-9]+$/) r = r " com.trusty.memory not running;"
		if (v["search_pid"] !~ /^[0-9]+$/) r = r " com.trusty.search not running;"
		printf "%s", r
	}'
}
