"""Records the wire-2 goldens for tests/pm_intake_wire2.rs (#12301).

Usage: python3 gen.py <architect checkout> <sha> > golden.json
Exports `scripts/` at <sha> (`git archive`, so the live checkout is only read)
and runs that copy in process with `time.time` pinned:
- `triage`: `pm_intake.poll_step` over a queue, the acks and replies beside
  it, cycle by cycle; records each cycle's `triage.jsonl` bytes added, the
  wake fingerprints, `pm_offset`, and the dry run's printed held lines.
- `digest`: `pm-digest.py main(argv)` over a queue and `digest-state.json`;
  records stdout, stderr, the exit code and the state file written.
The golden's `source` names the repo (the checkout's directory name, never a
path), the full sha, and the blob id of every script read.
"""
import contextlib, importlib.util, io, json, os, shutil, subprocess, sys, tempfile, time

REPO = sys.argv[1]
SHA = subprocess.check_output(["git", "-C", REPO, "rev-parse", sys.argv[2] + "^{commit}"], text=True).strip()
LABEL = os.path.basename(subprocess.check_output(["git", "-C", REPO, "rev-parse", "--show-toplevel"], text=True).strip())
EXPORT = os.path.realpath(tempfile.mkdtemp())
subprocess.run(f"git -C '{REPO}' archive {SHA} scripts | tar -x -C '{EXPORT}'", shell=True, check=True)
SCRIPTS = os.path.join(EXPORT, "scripts")
sys.dont_write_bytecode = True
sys.path.insert(0, SCRIPTS)
TMP = os.path.realpath(tempfile.mkdtemp())
INBOX = os.path.join(TMP, "inbox")
os.makedirs(INBOX)
os.environ["ARCHITECT_INBOX_DIR"] = INBOX
os.environ.pop("SUPERVISOR_INBOX_DIR", None)
NOW = [1_800_000_000.0]
time.time = lambda: NOW[0]

import pm_intake  # noqa: E402

spec = importlib.util.spec_from_file_location("pm_digest", os.path.join(SCRIPTS, "pm-digest.py"))
pm_digest = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pm_digest)


def blob(name):
    return subprocess.check_output(["git", "-C", REPO, "rev-parse", f"{SHA}:scripts/{name}"], text=True).strip()


def reset():
    shutil.rmtree(INBOX)
    os.makedirs(INBOX)


def write(name, lines):
    with open(os.path.join(INBOX, name), "a", encoding="utf-8") as f:
        for ln in lines:
            f.write(ln + "\n")


def read(name):
    p = os.path.join(INBOX, name)
    if not os.path.exists(p):
        return None
    with open(p, encoding="utf-8") as f:
        return f.read()


def alert_fn(kind, fp, detail, session, pane, now):
    return {"kind": kind, "fingerprint": fp, "session": session}


def mid(line):
    return pm_intake.msg_id(line)


def triage_case(name, cycles, acks=(), replies=()):
    """cycles: [(now, lines appended before the cycle)]."""
    out = []
    ack_rows = [json.dumps({"ts": "x", "id": mid(l), "outcome": "o"}) for l in acks]
    reply_rows = [json.dumps({"ts": "x", "id": mid(l), "outcome": "o"}) for l in replies]
    for dry in (False, True):
        reset()
        write("pm-acks.jsonl", ack_rows)
        write("mcp-replies.jsonl", reply_rows)
        state, steps = {}, []
        triage = os.path.join(INBOX, "triage.jsonl")
        for now, lines in cycles:
            NOW[0] = now
            write("pm-messages.jsonl", lines)
            before = read("triage.jsonl") or ""
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                alerts = pm_intake.poll_step(state, alert_fn, now, triage, dry)
            after = read("triage.jsonl")
            steps.append({"now": now, "lines": lines,
                          "alerts": [a["fingerprint"] for a in alerts if a],
                          "triage_added": None if after is None else after[len(before):],
                          "printed": buf.getvalue().splitlines(),
                          "pm_offset": state.get("pm_offset")})
        out.append({"dry_run": dry, "steps": steps})
    return {"name": name, "ack_rows": ack_rows, "reply_rows": reply_rows, "runs": out}


def digest_case(name, argv, lines, state=None, now=1_800_000_000.0):
    reset()
    NOW[0] = now
    write("pm-messages.jsonl", lines)
    if state is not None:
        with open(os.path.join(INBOX, "digest-state.json"), "w") as f:
            f.write(state)
    out, err, code = io.StringIO(), io.StringIO(), 0
    sys.argv = ["pm-digest.py"] + argv
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            rc = pm_digest.main(argv)
            code = rc or 0
        except SystemExit as e:
            code = e.code if isinstance(e.code, int) else 1
    return {"name": name, "argv": argv, "lines": lines, "state": state, "now": now,
            "stdout": out.getvalue(), "stderr": err.getvalue(), "code": code,
            "state_after": read("digest-state.json")}


def m(**kw):
    return json.dumps(kw, ensure_ascii=False)


T0 = 1_800_000_000.0
ack = m(ts="2027-01-15T08:00:00Z", session="tm-alpha", kind="ack", text="got it")
prog = m(ts="2027-01-15T08:00:01Z", session="tm-büro", kind="progress", pr=12, text="halfway — ünïcode")
fyi = m(ts="2027-01-15T08:00:02Z", kind="fyi", text="no session")
dec = m(ts="2027-01-15T08:00:03Z", session="tm-alpha", kind="decision", pr=7, text="merge?")
asks = m(ts="2027-01-15T08:00:04Z", session="tm-beta", kind="ack", text="which one?")
mcp_acked = m(ts="2027-01-15T08:00:05Z", source="mcp", session="mcp:x", sender="bot", kind="decision", text="acked already")
mcp_open = m(ts="2027-01-15T08:00:06Z", source="mcp", session="mcp:y", sender="bot", kind="decision", text="open")
urgent = m(ts="2027-01-15T08:00:07Z", session="tm-gamma", kind="fyi", urgent="prod", text="disk")
TRIAGE = [
    triage_case("held-reasons-and-answered", [
        (T0, [ack, prog, fyi, dec, asks, mcp_acked, mcp_open, urgent, "not json", "[1, 2]"]),
        (T0 + 60, [ack, dec, m(ts="2027-01-15T08:01:00Z", session="tm-alpha", kind="progress", text="later")]),
        (T0 + 1900, [ack]),
    ], acks=[mcp_acked]),
]

msgs = [
    m(ts="2027-01-15T07:59:59Z", session="tm-old", kind="ack", text="before the cutoff"),
    ack, prog, fyi, dec, asks, urgent,
    m(ts="2027-01-15T08:02:00Z", session="tm-alpha", kind="ack", text="second ack"),
    m(ts="2027-01-15T08:03:00Z", session="tm-a-very-long-session-name", kind="head", head="0123456789abcdef", text="x" * 200),
    m(ts="2027-01-15T08:04:00Z", session="tm-delta", kind="blocker", pr="34", text=""),
    m(ts="2027-01-15T08:05:00Z", session="tm-delta", kind=None, text="no kind"),
    m(session="tm-nots", kind="ack", text="no ts"),
    m(ts="15 Jan 2027", session="tm-badts", kind="ack", text="bad ts"),
    "not json",
    "",
]
many = [m(ts="2027-01-15T08:10:%02dZ" % i, session=f"tm-s{i:02d}", kind="progress", text=f"step {i}") for i in range(25)]
DIGEST = [
    digest_case("since-iso-no-advance", ["--since", "2027-01-15T08:00:00Z", "--no-advance"], msgs),
    digest_case("since-equals-form", ["--since=2027-01-15T08:01:30Z", "--no-advance"], msgs),
    digest_case("last-from-state-advances", [], msgs, state='{"last_wake": "2027-01-15T08:00:02Z"}'),
    digest_case("no-state-reads-from-start", ["--no-advance"], msgs),
    digest_case("bad-state-reads-from-start", ["--no-advance"], msgs, state="{not json"),
    digest_case("cap-overflow", ["--no-advance"], many),
    digest_case("cap-overflow-all", ["--no-advance", "--all"], many),
    digest_case("no-messages-file", ["--no-advance"], []),
    digest_case("help", ["-h"], []),
    digest_case("bad-arg", ["--bogus"], []),
]

names = ["pm_intake.py", "pm-digest.py", "pm_cursor.py", "task_tag.py", "architect_panel.py"]
json.dump({"source": {"repo": LABEL, "sha": SHA, "scripts": {n: blob(n) for n in names}},
           "triage": TRIAGE, "digest": DIGEST}, sys.stdout, indent=1, ensure_ascii=False)
print()
shutil.rmtree(EXPORT)
shutil.rmtree(TMP)
