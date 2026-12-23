"""Records the posted / relay-marker / relaunch_brief goldens for tests/session_posted_brief_parity.rs (#12289 W3a-1b).

Usage: python3 -I gen.py <trusty-tools checkout> <commit> > golden.json
Exports the bundled python/trusty-architect/scripts at <commit> (freeze_source.extract_bundled; #12433: the bundled
copy is the truth) and runs, each as a subprocess on synthetic input:
- marker: relay-marker.py <argv>, the pane text on stdin.
- posted: posted.sh <argv> with a stub tmux first on PATH. The stub logs its argv and answers the case's capture
  ({"out", "err", "exit"}); it never reaches a real tmux. PATH is the stub dir, then /usr/bin:/bin; the stub dir also
  holds `python3` (this interpreter). The run asserts `tmux` resolves to the stub before it starts.
- render / usage: relaunch_brief.py <argv>.
- sync: relaunch_brief.py sync <path> on a temp dir: the file's text before (or none), its mtime set to 1, then
  whether it was written (created, or the mtime moved), its text after and the directory listing.
relay.sh is never run. Nothing touches a real pane or the live Architect directory; every path is a temp dir.
The golden's `bundled_source` records the commit and the three scripts' blob ids.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

TOOLS, COMMIT = sys.argv[1], sys.argv[2]
NAMES = ["posted.sh", "relaunch_brief.py", "relay-marker.py"]
SRC = freeze_source.extract_bundled(TOOLS, COMMIT)
MARKER = os.path.join(SRC, "relay-marker.py")
POSTED = os.path.join(SRC, "posted.sh")
BRIEF = os.path.join(SRC, "relaunch_brief.py")
BASE_ENV = {"PATH": "/usr/bin:/bin", "LC_ALL": "en_US.UTF-8", "LANG": "en_US.UTF-8"}

RULE = "─" * 40
LEGACY = "supervisor"
PANE = [
    f"❯ [Ops {LEGACY} 13:10Z] User ruling (Ada): take option A",
    "⏺ Acknowledged.",
    "› Message from @9-28-26: [Ada Architect 13:20Z] Architect answer: merge on green",
    "⏺ Done.",
    f"› Message from @9-28-26: [Lin {LEGACY} 13:2xZ] User ruling (Ada): hold",
    "⏺ Holding.",
    "❯ [Architect 13:40Z] Architect question: which branch?",
    "⏺ main.",
    RULE,
    "❯ [Ada Architect 13:50Z] typed in the box, not submitted",
    RULE,
]
TEXT = "\n".join(PANE) + "\n"


def pane(*rows, box=True):
    tail = [RULE, "❯ [Ada Architect 23:59Z] draft", RULE] if box else []
    return "\n".join(list(rows) + tail) + "\n"


ODD = pane(
    "❯[Ada Architect 14:00Z] no space after the prompt",
    "❯  [Ada Architect 14:01Z] two spaces",
    "❯　[Ada Architect 14:02Z] an ideographic space",
    "›  Message from @a:b:   [Ada Architect 14:03Z] colon inside the sender",
    "› Message from @: [Ada Architect 14:04Z] no sender",
    "› Message from @x [Ada Architect 14:05Z] no colon",
    "⏺ [Ada Architect 14:06Z] quoted by the PM",
    "❯ [Ada  Architect 14:07Z] two spaces in the name",
    "❯ [9x Architect 14:08Z] a name that starts with a digit",
    f"❯ [{LEGACY} 14:09Z] a legacy marker with no name",
    "❯ [Ada Lovelace Architect 14:10Z] a two-word name",
    "❯ [Ada-Lin Architect 14:11Z] a hyphenated name",
    "❯ [Ada Architect 14:12] no Z",
    "❯ [Ada Architect 1:12Z] one hour digit",
    "❯ [Ada Architect ١٤:١٣Z] Arabic-Indic digits",
    "❯ [Ada Architect 14:1yZ] a y minute",
    "❯ [Ada Architect] a dim suggestion",
    "❯ [Ada Architect 14:14Z]",
    "❯ please ask the Architect 14:15Z",
)
LONG = pane("❯ [Ops Architect 15:00Z] " + "long relay text " * 20)
NO_BOX = pane(*PANE[:8], "❯ [Ada Architect 13:55Z] no box below, so it counts", box=False)
SHORT_RULE = "\n".join(PANE[:8] + ["─" * 9, "❯ [Ada Architect 13:56Z] under a short rule"]) + "\n"
LABELED = "\n".join(PANE[:8] + ["──────────── review ───", "❯ [Ada Architect 13:57Z] in a labeled box",
                                "──────────"]) + "\n"
INDENTED = "\n".join(PANE[:8] + ["   " + RULE + "  ", "❯ [Ada Architect 13:58Z] under an indented rule"]) + "\n"
LONG_LABEL = "\n".join(PANE[:8] + ["────────── " + "x" * 31 + "──", "❯ [Ada Architect 13:59Z] label too long"]) + "\n"
TWO_BOXES = "\n".join(PANE[:2] + [RULE, "❯ [Ada Architect 13:12Z] an old box, now history", RULE] + PANE[2:]) + "\n"


def mcase(name, argv, stdin):
    return {"kind": "marker", "name": name, "argv": argv, "stdin": stdin}


MARKER_CASES = [
    mcase("all_since_13_00", ["13:00Z"], TEXT),
    mcase("since_filters", ["13:15Z"], TEXT),
    mcase("none_after", ["13:45Z"], TEXT),
    mcase("since_without_z", ["13:15"], TEXT),
    mcase("since_with_newline", ["13:15Z\n"], TEXT),
    mcase("since_unicode_hour_digit", ["1٣:00Z"], TEXT),
    mcase("self_ada", ["13:00Z", "Ada"], TEXT),
    mcase("self_ops_spaced_lower", ["13:00Z", " ops "], TEXT),
    mcase("self_blank", ["13:00Z", "   "], TEXT),
    mcase("odd_lines", ["00:00Z"], ODD),
    mcase("odd_lines_self_ada", ["00:00Z", "Ada"], ODD),
    mcase("odd_lines_self_ada_love", ["00:00Z", "Ada Love"], ODD),
    mcase("odd_lines_self_ada_lovelace", ["00:00Z", "ada lovelace"], ODD),
    mcase("long_line_cut", ["00:00Z"], LONG),
    mcase("no_box", ["13:00Z"], NO_BOX),
    mcase("short_rule_is_no_box", ["13:00Z"], SHORT_RULE),
    mcase("labeled_rule_box", ["13:00Z"], LABELED),
    mcase("indented_rule_box", ["13:00Z"], INDENTED),
    mcase("label_too_long", ["13:00Z"], LONG_LABEL),
    mcase("two_boxes", ["13:00Z"], TWO_BOXES),
    mcase("crlf", ["13:00Z"], TEXT.replace("\n", "\r\n")),
    mcase("lone_cr", ["13:00Z"], TEXT.replace("\n", "\r")),
    mcase("empty_stdin", ["00:00Z"], ""),
    mcase("bad_since_hour", ["25:00Z"], TEXT),
    mcase("bad_since_short", ["13:5"], TEXT),
    mcase("bad_since_word", ["now"], TEXT),
    mcase("bad_since_minute", ["13:60Z"], TEXT),
    mcase("bad_since_two_z", ["13:00ZZ"], TEXT),
    mcase("no_since", [], TEXT),
]

CAP = ["capture-pane", "-p", "-J", "-t", "=tm-api:", "-S", "-400"]


def pcase(name, argv, out=TEXT, exit_code=0, err=""):
    return {"kind": "posted", "name": name, "argv": argv, "capture": {"out": out, "err": err, "exit": exit_code}}


POSTED_CASES = [
    pcase("hits", ["tm-api", "13:00Z"]),
    pcase("none", ["tm-api", "13:45Z"]),
    pcase("self_excluded", ["tm-api", "13:00Z", "Ada"]),
    pcase("extra_args_ignored", ["tm-api", "13:00Z", "Ada", "extra"]),
    pcase("empty_pane", ["tm-api", "00:00Z"], out=""),
    pcase("trailing_newlines", ["tm-api", "13:00Z"], out=TEXT + "\n\n\n"),
    pcase("no_since", ["tm-api"]),
    pcase("no_args", []),
    pcase("empty_since", ["tm-api", ""]),
    pcase("bad_since_after_capture", ["tm-api", "1:5"]),
    pcase("capture_fails", ["tm-api", "13:00Z"], out="", exit_code=1, err="can't find session: tm-api\n"),
]

RENDER_CASES = [
    ["render", "datg", "python3 /a/scripts/datg.py --project /p digest"],
    ["render", "datg", "x {y} & z {DIGEST_COMMAND}"],
    ["render", "dbatg", "/p/.trusty-mpm/dbatg/u1"],
    ["render", "dbatg", "/p/l", "/p/l/cron-prompts.md"],
    ["render", "dbatg", "/p/{CRON_PROMPTS_SENTENCE}", "/c {path}"],
    ["render", "dbatg", "/p/l", ""],
    [],
    ["render"],
    ["render", "datg"],
    ["render", "datg", "a", "b"],
    ["render", "dbatg", "a", "b", "c"],
    ["render", "other", "x"],
    ["sync"],
    ["sync", "a", "b"],
    ["bogus"],
]

STAMPED = "<!-- brief-id: MB0042 -->\n# MB0042: PM relaunch resume\n\nold text\n"
SYNC_CASES = [
    {"name": "create", "rel": "local/briefs/relaunch-resume.md", "existing": None},
    {"name": "noop", "rel": "relaunch-resume.md", "existing": None, "from": "create"},
    {"name": "noop_crlf", "rel": "relaunch-resume.md", "existing": None, "from": "create", "crlf": True},
    {"name": "header_kept", "rel": "relaunch-resume.md", "existing": STAMPED},
    {"name": "header_kept_noop", "rel": "relaunch-resume.md", "existing": None, "from": "header_kept"},
    {"name": "no_heading", "rel": "relaunch-resume.md", "existing": "just text\nno heading\n"},
    {"name": "empty_file", "rel": "relaunch-resume.md", "existing": ""},
    {"name": "hash_without_space", "rel": "relaunch-resume.md", "existing": "#x\n## two\n# Real\nbody\n"},
]


def run(argv, stdin=b"", env=None):
    r = subprocess.run(argv, input=stdin, capture_output=True, env=env or BASE_ENV, timeout=60)
    return {"stdout": r.stdout.decode(), "stderr": r.stderr.decode(), "code": r.returncode}


STUB = "#!" + sys.executable + r'''
import json, os, sys
d = os.environ["STUB_DIR"]
with open(os.path.join(d, "calls.jsonl"), "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")
sc = json.load(open(os.path.join(d, "scenario.json")))
sys.stdout.write(sc["out"])
sys.stderr.write(sc["err"])
sys.exit(sc["exit"])
'''


def posted(case):
    d = tempfile.mkdtemp()
    b = os.path.join(d, "bin")
    os.makedirs(b)
    with open(os.path.join(b, "tmux"), "w") as f:
        f.write(STUB)
    os.chmod(os.path.join(b, "tmux"), 0o755)
    os.symlink(sys.executable, os.path.join(b, "python3"))
    with open(os.path.join(d, "scenario.json"), "w") as f:
        json.dump(case["capture"], f)
    env = dict(BASE_ENV, PATH=b + ":" + BASE_ENV["PATH"], STUB_DIR=d, HOME=d)
    # The stub, never a real tmux, answers posted.sh's capture.
    assert shutil.which("tmux", path=env["PATH"]) == os.path.join(b, "tmux")
    res = run([POSTED, *case["argv"]], env=env)
    calls = os.path.join(d, "calls.jsonl")
    res["calls"] = [json.loads(l) for l in open(calls)] if os.path.exists(calls) else []
    shutil.rmtree(d)
    return res


def listing(d):
    return sorted(os.path.relpath(os.path.join(r, f), d) for r, _, fs in os.walk(d) for f in fs)


def sync(case, done):
    d = tempfile.mkdtemp()
    path = os.path.join(d, case["rel"])
    existing = case["existing"]
    if "from" in case:
        existing = done[case["from"]]["after"]
        if case.get("crlf"):
            existing = existing.replace("\n", "\r\n")
    if existing is not None:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8", newline="") as f:
            f.write(existing)
        os.utime(path, (1, 1))
    res = run([sys.executable, BRIEF, "sync", path])
    with open(path, encoding="utf-8", newline="") as f:
        after = f.read()
    written = existing is None or os.stat(path).st_mtime != 1
    out = {"kind": "sync", "name": case["name"], "rel": case["rel"], "existing": existing, "after": after,
           "written": written, "files": listing(d), **res}
    shutil.rmtree(d)
    return out


def main():
    cases = []
    for c in MARKER_CASES:
        cases.append({**c, **run([sys.executable, MARKER, *c["argv"]], stdin=c["stdin"].encode())})
    for c in POSTED_CASES:
        cases.append({**c, **posted(c)})
    for argv in RENDER_CASES:
        cases.append({"kind": "render", "argv": argv, **run([sys.executable, BRIEF, *argv])})
    done = {}
    for c in SYNC_CASES:
        done[c["name"]] = sync(c, done)
        cases.append(done[c["name"]])
    doc = {"bundled_source": freeze_source.bundled_source(TOOLS, COMMIT, NAMES), "cases": cases}
    json.dump(doc, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")


main()
