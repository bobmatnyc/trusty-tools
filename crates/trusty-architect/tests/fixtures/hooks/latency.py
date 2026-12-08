"""Measures per-turn hook latency, Rust binary against the Python script (#12291 W3c-4, AC3 of #12034).

Run: env -i PATH=/usr/bin:/bin HOME=/tmp/aq-w3c4/home python3 -I latency.py <hooks binary> <architect checkout> <commit>
     <root> [runs] [--keep]
<root> must be a new directory under /tmp; it is removed at exit unless --keep is given. The script exports
scripts/ at <commit> with `git archive` into <root>/repo (an ARCHITECT.md beside it), then times each hook on one
golden case per hook, the same input for both implementations: footer-absent, start-session (golden.json),
prose-poll and the empty dedupe build (golden_w3c2.json).
Every run gets a fresh world under <root>/w and starts under `env -i` with PATH, HOME=<root>/home and the case's own
variables, so no real home, transcript, ledger or config is read. The Python runs through a wrapper shaped like
today's `.sh` (`exec python3 <script> 2>/dev/null || exit 0`) pointing at the export; the Rust runs the binary in
its world. Runs alternate between implementations. Run 1 of each is reported as cold; p50/p95/max are over the rest.
AC3 reference: today's shell start, the same wrapper exec'ing `python3 -c ''`. PASS when, for every hook, the Rust
warm p95 sits under the shell-start p50, every output matches, and the slow-tmux Stop run (a per-PM ledger plus a
`tmux` that never answers, so the 5 s pane-lookup bound fires) ends inside the 10 s Stop hook timeout and lasts at
least 4 s (shorter means the slow path was not exercised). The cold run is reported on its own line, not gated: the
first exec of a new binary pays the macOS executable scan once, as the first Python run pays its bytecode compile.
Prints the table and PASS or FAIL; exits 0 or 1.
No owner name is read or written: the Rust side uses the synthetic owner `Ann`.
"""
import io
import json
import os
import shlex
import shutil
import subprocess
import sys
import tarfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
OWNER = "Ann"
STOP_BUDGET = 10.0  # the Stop hook `timeout` in the Architect's .claude/settings.json
SLOW_FLOOR = 4.0  # under this, the 5 s tmux bound never fired: the slow path was not exercised
WRAP = {"dash-footer-stop": "dash-footer-stop.py", "ilio-start": "ilio-start.py", "ilio-stop": "ilio-stop.py",
        "pending-hook-dedupe": "pending_hook_dedupe.py"}


def golden(name):
    with open(os.path.join(HERE, name), encoding="utf-8") as f:
        return json.load(f)


def case(cases, name):
    return next(c for c in cases if c["name"] == name)


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


class Bench:
    def __init__(self, binary, checkout, commit, root):
        self.bin, self.root = binary, root
        self.repo = os.path.join(root, "repo")
        self.home = os.path.join(root, "home")
        os.makedirs(self.home)
        tar = subprocess.run(["git", "-C", checkout, "archive", commit, "scripts"], capture_output=True, check=True)
        with tarfile.open(fileobj=io.BytesIO(tar.stdout)) as t:
            t.extractall(self.repo, filter="data")
        write(os.path.join(self.repo, "ARCHITECT.md"), "synthetic\n")
        self.wrappers = {k: self._wrapper(k, "exec python3 " + shlex.quote(os.path.join(self.repo, "scripts", v)))
                         for k, v in WRAP.items()}
        self.wrappers["shell-start"] = self._wrapper("shell-start", "exec python3 -c ''")
        self.g1, self.g2 = golden("golden.json"), golden("golden_w3c2.json")

    def _wrapper(self, name, line):
        path = os.path.join(self.root, "wrap", name + ".sh")
        write(path, "#!/bin/sh\n" + line + " 2>/dev/null || exit 0\n")
        return path

    def reset_repo(self):
        """The Python keeps its state in the export (inbox/, local/); clear it so every run starts alike."""
        for d in ("inbox", "local"):
            shutil.rmtree(os.path.join(self.repo, d), ignore_errors=True)
        # model_cases.tick spawns at most once per 10 min; a fresh tick.json is the steady state and spawns nothing.
        write(os.path.join(self.repo, "local", "model-compare", "tick.json"), json.dumps({"last": time.time()}))

    def world(self, hook, impl, slow=False):
        """(cwd, stdin bytes, case env, expected stdout or None) for one fresh run."""
        w = os.path.join(self.root, "w", f"{hook}-{impl}")
        shutil.rmtree(w, ignore_errors=True)
        os.makedirs(w)
        write(os.path.join(w, "ARCHITECT.md"), "synthetic\n")
        if impl == "py":
            self.reset_repo()
        cwd = w if impl == "rust" else self.repo
        if hook == "dash-footer-stop":
            c = case(self.g1["footer"], "footer-absent")
            for rel, text in c["files"].items():
                write(os.path.join(w, rel), text)
            write(os.path.join(w, "t.jsonl"), c["transcript"])
            return cwd, c["stdin"].replace("<W>", w).encode(), {"DASHBOARD_ROOT": w + "/store"}, c["stdout"]
        if hook == "ilio-start":
            c = case(self.g1["start"], "start-session")
            return cwd, c["stdin"].encode(), {}, c["stdout"]
        if hook == "ilio-stop":
            c = case(self.g2["stop"], "prose-poll")
            write(os.path.join(w, "il/.trusty-mpm/datg/state.json"), json.dumps(self.g2["state"]))
            if slow:  # a per-PM ledger makes datg ask tmux for the pane's session; the answer never comes
                write(os.path.join(w, "il/.trusty-mpm/datg/aq-pm/state.json"), json.dumps(self.g2["state"]))
            os.makedirs(os.path.join(w, "ilio"))
            write(os.path.join(w, "t.jsonl"), "\n".join(c["transcript"]) + "\n")
            env = {"ILIO_PROJECT": w + "/il", "ILIO_DIR": w + "/ilio"}
            return cwd, c["stdin"].replace("<W>", w).encode(), env, c["stdout"]
        c = case(self.g2["dedupe"]["build"], "empty")
        # Rust sources are no-ops until the cutover, so only the Rust output is pinned; the Python reads its
        # (empty) export and prints its own context line.
        want = c["stdout"].replace("<OWNER>", OWNER) + "\n" if impl == "rust" else None
        return cwd, json.dumps(c["d"]).encode(), {}, want

    def argv(self, hook, impl, env, path):
        e = ["/usr/bin/env", "-i", "PATH=" + path, "HOME=" + self.home]
        e += [f"{k}={v}" for k, v in sorted(env.items())]
        if impl == "rust":
            return e + ["ARCHITECT_OWNER_NAME=" + OWNER, self.bin, hook]
        return e + ["/bin/sh", self.wrappers[hook]]

    def once(self, hook, impl, path, extra=None):
        cwd, stdin, env, want = self.world(hook, "py" if impl == "shell" else impl, slow=bool(extra))
        env = dict(env, **(extra or {}))
        argv = (["/usr/bin/env", "-i", "PATH=" + path, "HOME=" + self.home, "/bin/sh", self.wrappers["shell-start"]]
                if impl == "shell" else self.argv(hook, impl, env, path))
        t0 = time.perf_counter()
        p = subprocess.run(argv, input=stdin, capture_output=True, cwd=cwd, timeout=60)
        dt = time.perf_counter() - t0
        out = p.stdout.decode("utf-8", "replace").replace(cwd, "<W>")
        if impl == "shell":
            ok = p.returncode == 0 and not out
        elif hook == "ilio-start":
            ok = out.replace(self.repo, "<REPO>").replace("<W>", "<REPO>") == want
        elif want is None:
            ok = out.startswith('{"hookSpecificOutput"')
        else:
            ok = out == want
        return dt, ok and p.returncode == 0


def stats(xs):
    s = sorted(xs)
    pick = lambda q: s[min(len(s) - 1, int(round(q * (len(s) - 1))))]  # noqa: E731
    return pick(0.5), pick(0.95), s[-1]


def main():
    args = [a for a in sys.argv[1:] if a != "--keep"]
    binary, checkout, commit, root = args[:4]
    runs = int(args[4]) if len(args) > 4 else 50
    root = os.path.realpath(root)
    if not root.startswith(("/tmp/", "/private/tmp/")) or os.path.exists(root):
        sys.exit("root must be a new directory under /tmp")
    if not os.environ.get("HOME", "").startswith(("/tmp/", "/private/tmp/")):
        sys.exit("run under env -i with HOME under /tmp")
    try:
        return measure(binary, checkout, commit, root, runs)
    finally:
        if "--keep" not in sys.argv[1:]:
            shutil.rmtree(root, ignore_errors=True)


def measure(binary, checkout, commit, root, runs):
    b = Bench(binary, checkout, commit, root)
    path = os.environ["PATH"]
    hooks = list(WRAP)
    times = {(h, i): [] for h in hooks for i in ("rust", "py")}
    shell, bad = [], []
    for n in range(runs + 1):
        for h in hooks:
            for impl in ("rust", "py"):
                dt, ok = b.once(h, impl, path)
                times[(h, impl)].append(dt)
                if not ok:
                    bad.append(f"{h}/{impl}/run{n}")
        dt, ok = b.once("ilio-start", "shell", path)
        shell.append(dt)
        if not ok:
            bad.append(f"shell-start/run{n}")
    # The slow run: a tmux that never answers, reached through TMUX_PANE (ilio-stop's pane lookup).
    slow = os.path.join(root, "slowbin")
    write(os.path.join(slow, "tmux"), "#!/bin/sh\nexec sleep 37\n")
    os.chmod(os.path.join(slow, "tmux"), 0o755)
    slow_t = {"rust": [], "py": []}
    for n in range(3):
        for impl in slow_t:
            dt, ok = b.once("ilio-stop", impl, slow + ":" + path, {"TMUX_PANE": "%aq1"})
            slow_t[impl].append(dt)
            if not ok:
                bad.append(f"ilio-stop-slow/{impl}/run{n}")

    ms = lambda x: f"{x * 1000:8.1f}"  # noqa: E731
    sp50 = stats(shell[1:])[0]
    print(f"runs per cell: {runs} warm + 1 cold; times in ms")
    print(f"{'hook':22} {'impl':6} {'cold':>8} {'p50':>8} {'p95':>8} {'max':>8}")
    s = stats(shell[1:])
    print(f"{'shell-start (AC3 ref)':22} {'py':6} {ms(shell[0])} {ms(s[0])} {ms(s[1])} {ms(s[2])}")
    fail, cold = list(bad), []
    for h in hooks:
        for impl in ("rust", "py"):
            xs = times[(h, impl)]
            s = stats(xs[1:])
            print(f"{h:22} {impl:6} {ms(xs[0])} {ms(s[0])} {ms(s[1])} {ms(s[2])}")
            if impl == "rust" and not s[1] < sp50:
                fail.append(f"{h}: rust p95 {ms(s[1])} not under shell-start p50 {ms(sp50)}")
            if impl == "rust" and not xs[0] < sp50:
                cold.append(f"{h} {ms(xs[0]).strip()}")
    for impl, xs in slow_t.items():
        print(f"{'ilio-stop slow tmux':22} {impl:6} max {ms(max(xs))} over {len(xs)} runs (budget {STOP_BUDGET:.0f} s)")
    if max(slow_t["rust"]) >= STOP_BUDGET:
        fail.append("rust slow-tmux Stop run reached the budget")
    if max(slow_t["rust"]) < SLOW_FLOOR:
        fail.append(f"rust slow-tmux Stop run max {ms(max(slow_t['rust'])).strip()} ms under {SLOW_FLOOR:.0f} s: "
                    "the slow path was not exercised")
    if cold:
        print(f"cold note (not gated): rust first run over shell-start p50 {ms(sp50).strip()} ms: " + ", ".join(cold))
    if bad:
        print("output mismatch: " + ", ".join(bad[:10]))
    print("FAIL: " + "; ".join(fail) if fail else "PASS")
    return 1 if fail else 0


if __name__ == "__main__":
    sys.exit(main())
