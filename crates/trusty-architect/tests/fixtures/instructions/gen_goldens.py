"""Write goldens.json: what the Architect's instructions scripts do with a synthetic world (#12283).

Run: python3 -I gen_goldens.py --scrub-pattern <regex> <architect checkout>
  or: python3 -I gen_goldens.py --list   (print the steps, as [case name or null, step], and record nothing)
  or: ARCHITECT_GOLDENS_SCRUB_PATTERN=<regex> python3 -I gen_goldens.py <architect checkout>
<regex> matches the owner name the scripts hard-code. It is not stored here, so the script refuses to run
without it: a run with no pattern would write the real name into goldens.json.
It imports instructions.py (and through it instructions_adr.py, instructions_intake.py, instructions_verify.py,
dashboard_store.py, dashboard_schema.py) from <checkout>/scripts and only reads that checkout. Every name, id, quote
and path in the world is made up. The world is built in a temporary folder W; recorded text has W replaced by "<W>"
and the owner name the scripts hard-code replaced by OWNER, so no real name or home path reaches the goldens.
"""
import argparse
import contextlib
import io
import json
import os
import re
import shutil
import sys
import tempfile

# #12283: the owner's name is never written in this file; the caller supplies the pattern that matches it.
SCRUB_ENV = "ARCHITECT_GOLDENS_SCRUB_PATTERN"


def parse_args(argv):
    ap = argparse.ArgumentParser(description="Write goldens.json from an Architect checkout.")
    ap.add_argument("checkout", help="path to the Architect checkout")
    ap.add_argument("--scrub-pattern", default=os.environ.get(SCRUB_ENV, ""),
                    help=f"regex for the owner name the scripts hard-code (default: ${SCRUB_ENV})")
    a = ap.parse_args(argv)
    if not a.scrub_pattern.strip():
        ap.error(f"no scrub pattern: pass --scrub-pattern or set {SCRUB_ENV}; "
                 "without one the owner's real name would be written into goldens.json")
    try:
        re.compile(a.scrub_pattern)
    except re.error as e:
        ap.error(f"--scrub-pattern is not a valid regex: {e}")
    return a


# #14222: `--list` prints the steps as JSON for the parity test; it imports nothing from a checkout and writes nothing.
LIST = sys.argv[1:] == ["--list"]
if not LIST:
    ARGS = parse_args(sys.argv[1:])
    CHECKOUT = os.path.abspath(ARGS.checkout)
    sys.path.insert(0, os.path.join(CHECKOUT, "scripts"))
    import dashboard_schema as dsch  # noqa: E402
    import dashboard_store as ds  # noqa: E402
    import instructions as ins  # noqa: E402
    import instructions_intake as intake  # noqa: E402
    import instructions_verify as iv  # noqa: E402
    HARD_CODED = re.compile(r"\b(?:" + ARGS.scrub_pattern + r")\b")   # the owner name instructions.py writes into its own sentences
    SCHEMA_NOTE = re.compile(r"\s*\((?:" + ARGS.scrub_pattern + r") [^)]*\)")   # the schema's parenthesised owner notes

NOW = "2026-01-20T12:00:00Z"
OWNER = "Pat"
S1 = "11111111-2222-4333-8444-555555555555"
S2 = "66666666-7777-4888-9999-aaaaaaaaaaaa"


def u(n):
    return f"00000000-0000-4000-8000-{n:012x}"


def user(n, ts, content, **extra):
    return dict({"type": "user", "uuid": u(n), "timestamp": ts, "sessionId": S1, "message": {"role": "user", "content": content}}, **extra)


TURNS = {
    1: ("2026-01-10T09:00:00.123Z", "From now on, run the lint gate before every push to a shared branch."),
    2: ("2026-01-11T10:00:00Z", "Also include the doc pointer lint in that gate, every time we push."),
    3: ("2026-01-12T10:00:00Z", "[relayed via Codex] Keep every gate run under ten minutes of wall time."),
    4: ("2026-01-13T10:00:00Z", "Forget that, instead run the full test suite before each push."),
    12: ("2026-01-16T09:00:00Z", "What does the gate check before a push to the shared branch today"),
    13: ("2026-01-16T10:00:00Z", "Make sure the dashboard footer stays on one line in every view we ship."),
    15: ("2026-01-16T11:00:00Z", "Write the weekly summary in short sentences with no jargon at all, please."),
}


def transcript():
    rows = [user(n, ts, text) for n, (ts, text) in sorted(TURNS.items()) if n < 12]
    rows += [
        user(5, "2026-01-13T11:00:00Z", "A sidechain prompt that looks like an owner turn but is not one.", isSidechain=True),
        user(6, "2026-01-13T11:01:00Z", [{"type": "tool_result", "tool_use_id": "t1", "content": "tool output here"}]),
        user(7, "2026-01-13T11:02:00Z", "<system-reminder>hook text that is long enough to count as a turn</system-reminder>"),
        user(8, "2026-01-13T11:03:00Z", "[note Architect 11:03Z] a relay the Architect wrote itself, long enough to count"),
        {"type": "attachment", "uuid": u(9), "timestamp": "2026-01-14T08:00:00Z",
         "attachment": {"type": "queued_command", "origin": {"kind": "human"}, "source_uuid": u(19), "timestamp": "2026-01-14T08:00:00Z",
                        "prompt": "Please keep the status page answers short and in plain words always."}},
        user(10, "2026-01-16T08:00:00Z", "ok"),
        user(11, "2026-01-16T08:30:00Z", "is it done?"),
        user(12, TURNS[12][0], [{"type": "text", "text": TURNS[12][1] + "?"}]),
        user(13, *TURNS[13]),
        user(14, "2026-01-16T10:30:00Z", "Resume from the Architect IL and carry on with the queued work items."),
        {"type": "assistant", "uuid": u(20), "timestamp": "2026-01-16T10:31:00Z", "message": {"role": "assistant", "content": "an answer"}},
        user(15, *TURNS[15]),
        user(16, "2026-01-16T12:00:00Z", "Ｆｕｌｌ－ｗｉｄｔｈ text and the ﬁ ligature, typed by the owner on purpose."),
        user(21, "2026-01-16T12:10:00Z", "Summary of the earlier turns: run the lint gate before every push, please.", isCompactSummary=True),
        user(22, "2026-01-16T12:20:00Z", "<bash-input>lint --all</bash-input>\n<bash-stdout>no findings; rerun with --fix?</bash-stdout>"),
    ]
    return "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows) + "this line is not json\n"


def src(n, role="origin", quote=None, **extra):
    ts, text = TURNS[n]
    return dict({"cite": {"channel": "chat", "ref": f"claude:{S1}#{u(n)}", "ts": ts}, "quote": quote or text, "role": role}, **extra)


def spec(title, text, sources, **extra):
    base = {"title": title, "text": text, "scope": "fleet", "applies_when": "every push to a shared branch", "can_be_marked_done": False,
            "sources": sources}
    return json.dumps(dict(base, **extra), ensure_ascii=False)


CODEX = {"cite": {"channel": "chat", "ref": "codex:abcdef123456", "ts": "2026-01-12T11:00:00Z"}, "quote": "keep gate logs in the scratch folder only", "role": "origin"}
PALACE = {"cite": {"channel": "palace", "ref": "palace:drawer-17", "ts": "2026-01-05T08:00:00Z"}, "quote": "Ask before you spend more than an hour on a flaky test.", "role": "origin"}
QUEUED = {"cite": {"channel": "chat", "ref": f"claude:{S1}#{u(19)}", "ts": "2026-01-14T08:00:00Z"}, "quote": "keep the status page answers short ... plain words", "role": "origin"}
DASH = {"cite": {"channel": "dashboard", "ref": "dash:Dq3@2026-01-14T11:00:00Z", "ts": "2026-01-14T11:00:00Z"}, "quote": "keep the release notes in the changelog folder", "role": "origin"}
PRUNED = {"cite": {"channel": "dashboard", "ref": "dash:Dp5@2026-01-09T08:00:00Z", "ts": "2026-01-09T08:00:00Z"}, "quote": "Ship the pruned decision as written", "role": "sharpens"}
RECYCLED = {"cite": {"channel": "dashboard", "ref": "dash:Dq3@2026-01-01T00:00:00Z", "ts": "2026-01-01T00:00:00Z"}, "quote": "keep the release notes in the changelog folder", "role": "sharpens"}

A = spec("Lint before push", "Run the lint gate before every push to a shared branch.", [src(1)], tags=["gates"], rationale="a standing gate rule")
# A step is an argv or a file change; a pair is (case name, step), for a case tests/fixtures/open_cases/ lists or listed.
STEPS = [
    ["next"],
    ["create", "--json", A, "--dry-run"],
    ["create", "--json", A],
    ["create", "--json", spec("Has an end", "x", [src(1)], done_when="the gate is green")],
    ["create", "--json", spec("Is a task", "x", [src(1)], can_be_marked_done=True)],
    ["create", "--json", json.dumps({"title": "t", "text": "x", "scope": "fleet", "applies_when": "always", "sources": [src(1)]})],
    ["create", "--json", spec("No applies", "x", [src(1)], applies_when="  ")],
    ["create", "--json", spec("Long applies", "x", [src(1)], applies_when="a" * 201)],
    ["create", "--json", spec("Bad quote", "x", [src(1, quote="words the owner never typed at all")])],
    ["create", "--json", spec("Too short", "x", [src(1, quote="lint gate")])],
    ["create", "--json", spec("Wrong time", "x", [dict(src(1), cite={"channel": "chat", "ref": f"claude:{S1}#{u(1)}", "ts": "2026-01-10T09:00:00.999Z"})])],
    ["create", "--json", spec("Sidechain", "x", [{"cite": {"channel": "chat", "ref": f"claude:{S1}#{u(5)}", "ts": "2026-01-13T11:00:00Z"}, "quote": "A sidechain prompt that looks", "role": "origin"}])],
    ["create", "--json", spec("Missing session", "x", [{"cite": {"channel": "chat", "ref": f"claude:{S2}#{u(1)}", "ts": "2026-01-10T09:00:00Z"}, "quote": "run the lint gate", "role": "origin"}])],
    ["create", "--json", spec("Bad ref", "x", [{"cite": {"channel": "chat", "ref": "slack:abc", "ts": "2026-01-10T09:00:00Z"}, "quote": "run the lint gate", "role": "origin"}])],
    ("missing-sources-text", ["create", "--json", spec("No sources", "x", [])]),
    ["create", "--json", spec("Gate logs", "Keep gate logs in the scratch folder, and keep each gate run under ten minutes.",
                              [CODEX, src(3, role="sharpens", quote="Keep every gate run under ten minutes")], scope="project:demo")],
    ["create", "--json", spec("Flaky tests", "Ask before spending more than an hour on a flaky test.", [PALACE], migrated=True,
                              architect_notes=["from the pilot backfill"], kind="approval")],
    ["create", "--json", spec("Short answers", "Keep status page answers short and in plain words.", [QUEUED], kind="limit",
                              effective={"until": "2026-01-15T00:00:00Z"}, params={"words": 40}, scope="project:demo")],
    ["create", "--json", spec("Release notes", "Keep the release notes in the changelog folder.", [DASH, PRUNED])],
    ["create", "--json", spec("Recycled", "x", [RECYCLED])],
    ["amend", "IN0000", "--json", json.dumps({"text": "Run the lint gate and the doc pointer lint before every push to a shared branch.",
                                               "sources": [src(2, role="sharpens", quote="include the doc pointer lint in that gate")],
                                               "can_be_marked_done": False, "rationale": "sharpened", "reason": "owner added a lint"})],
    ["amend", "IN0000", "--json", json.dumps({"text": "Run the full test suite.", "sources": [src(4, role="sharpens")], "can_be_marked_done": False})],
    ["amend", "IN0000", "--json", json.dumps({"text": "Run the lint gate and the doc pointer lint before every push to a shared branch.", "sources": [src(2)], "can_be_marked_done": False})],
    ["amend", "IN0000", "--json", json.dumps({"text": "Something new.", "sources": [src(2)]})],
    ["amend", "INzz", "--json", "{}"],
    ["supersede", "IN0001", "--json", spec("Gate logs v2", "Keep gate logs in the scratch folder.", [src(2)], basis="explicit")],
    ["supersede", "IN0000", "--json", spec("Full suite before push", "Run the full test suite before each push.", [src(4)], basis="explicit", reason="owner changed the gate")],
    ["supersede", "IN0000", "--json", spec("Again", "x", [src(4)], basis="explicit")],
    ["supersede", "IN0004", "--json", spec("Notes v2", "Keep the release notes in the changelog folder only.", [DASH], basis="answer")],
    ["reclassify", "IN0003", "--task-ref", "Tq2", "--note", "  it can be marked done once the page is short  "],
    ["reclassify", "IN0002", "--task-ref", "Tzz9", "--note", "x"],
    ["reclassify", "IN0002", "--task-ref", "Dq3", "--note", "x"],
    ["reclassify", "IN0002", "--task-ref", "Tq7", "--note", "x"],
    ["reclassify", "IN0002", "--task-ref", "X1", "--note", "x"],
    ["reclassify", "IN0002", "--task-ref", "ar-Tzz91", "--note", "   "],
    ["reclassify", "IN0003", "--task-ref", "ar-Tzz91", "--note", "again"],
    ["show", "IN0000"], ["show", "IN0003"], ["show", "IN0005"], ["show", "IN00ff"], ["show", "nope"],
    ["digest"], ["digest", "--scope", "project:demo"], ["digest", "--scope", "project:other"], ["digest", "--max-tokens", "20"],
    ["verify", "IN0002"], ["verify", "IN0005"],
    ["check"],
    ["intake"],
    {"line": True},
    ["dispose", f"claude:{S1}#{u(12)}", "--note", "a question"],
    ["dispose", "--through", "2026-01-16T09:30:00Z", "--note", "sweep"],
    ["dispose", f"claude:{S1}#{u(12)}", "--as", "qa", "--q", "Qr4"],
    ["dispose", f"claude:{S1}#{u(13)}", "--as", "decision", "--d", "Dnope"],
    ["dispose", f"claude:{S1}#{u(13)}", "--as", "decision"],
    ["dispose", f"claude:{S1}#{u(13)}", "--as", "task", "--t", "ar-Tzz91"],
    ["dispose", "--through", "2026-01-16T09:30:00Z", "--as", "task", "--t", "Tq2"],
    ["dispose", f"claude:{S1}#{u(11)}", "--as", "throwaway", "--note", ""],
    ["dispose", "codex:abcdef123456", "--note", "x"],
    ["dispose", "--through", "yesterday", "--note", "x"],
    ["dispose", "--note", "x"],
    ["intake"],
    # #14222: before `apply-action`, whose new sources move the watermark past this turn; the next `intake` shows it filed.
    ("dispose-shell-transcript", ["dispose", f"claude:{S1}#{u(22)}", "--as", "throwaway", "--note", "shell output"]),
    ["dispose", "--through", "2026-01-16T11:30:00Z", "--as", "throwaway", "--note", "older chatter"],
    ["dispose", "dash:Qr4@2026-01-16T13:00:00Z", "--note", "answered in the Q&A already"],
    ["intake"],
    {"line": True},
    {"write": "local/owner-queue/instructions/IN0002.json", "patch": {"owner_action": {"type": "confirm", "rev": 1, "at": "2026-01-17T09:00:00Z", "by": OWNER, "status": "new"}}},
    {"write": "local/owner-queue/instructions/IN0006.json", "patch": {"owner_action": {"type": "correct", "text": "Keep the release notes in the changelog folder and nowhere else.", "at": "2026-01-17T09:05:00.250Z", "by": OWNER, "status": "new"}}},
    {"write": "local/owner-queue/instructions/IN0001.json", "patch": {"owner_action": {"type": "adr", "at": "2026-01-17T09:10:00Z", "by": OWNER, "status": "new", "project": "demo"}}},
    {"write": "local/owner-queue/instructions/IN0005.json", "patch": {"owner_action": {"type": "adr", "at": "2026-01-17T09:20:00Z", "by": OWNER, "status": "new"}}},
    ["apply-action", "IN0002"],
    ["apply-action", "IN0002"],
    ["apply-action", "IN0006", "--text", "Keep the release notes in the changelog folder and nowhere else.", "--reply", "reworded"],
    ["apply-action", "IN0001"],
    ["apply-action", "IN0005", "--reply", "drafted"],
    ["adr-link", "IN0002", "docs/adr/0001-full-suite-before-push.md"],
    ["adr-link", "IN0002", "docs/adr/0001-full-suite-before-push.md"],
    ["adr-link", "IN0002", "docs/adr/0003-keep-gates.md", "--project", "demo"],
    ["adr-link", "IN0002", "<W>/projects/demo/docs/adr/0009-not-an-adr.md", "--project", "<W>/projects/demo"],
    ["adr-link", "IN0002", "docs/adr/0042-missing.md"],
    ["adr-link", "IN0002", "x.md", "--project", "nowhere"],
    ["show", "IN0006"],
    {"remove": "transcripts/{PROJ}/" + S1 + ".jsonl"},
    ["verify", "IN0005"],
    ["check"],
    ["check", "--write"],
    ["check"],
    {"copy": "transcripts-src/" + S1 + ".jsonl", "to": "transcripts/{PROJ}/" + S1 + ".jsonl"},
    ["create", "--json", "{not json"],
    # #14222: refusals the script gained at ed5ef9b910 (channel, role) and 57cb71a473 (compaction summary), and kinds not recorded before.
    ("unknown-channel", ["create", "--json", spec("Bad channel", "x", [dict(src(1), cite=dict(src(1)["cite"], channel="slack"))])]),
    ("unknown-role", ["create", "--json", spec("Bad role", "x", [src(1, role="boss")])]),
    ("compaction-summary", ["create", "--json", spec("Compaction", "x", [{"cite": {"channel": "chat", "ref": f"claude:{S1}#{u(21)}", "ts": "2026-01-16T12:10:00Z"}, "quote": "run the lint gate before every push", "role": "origin"}])]),
    ("missing-title", ["create", "--json", spec("", "x", [src(1)])]),
    ("six-tags", ["create", "--json", spec("Six tags", "x", [src(1)], tags=list("abcdef"))]),
    ("refused-kind", ["create", "--json", spec("Bad kind", "x", [src(1)], kind="nonsense")]),
    ("blank-quote", ["create", "--json", spec("No quote", "x", [src(1, quote=" ")])]),
    ("amend-ended-record", ["amend", "IN0000", "--json", json.dumps({"text": "New words.", "sources": [src(2)], "can_be_marked_done": False})]),
    ("amend-without-source", ["amend", "IN0005", "--json", json.dumps({"text": "New words.", "sources": [], "can_be_marked_done": False})]),
    ("correction-without-text", {"write": "local/owner-queue/instructions/IN0006.json", "patch": {"owner_action": {"type": "correct", "text": "Say it another way.", "at": "2026-01-17T10:00:00Z", "by": OWNER, "status": "new"}}}),
    ("correction-without-text", ["apply-action", "IN0006"]),
    ["next"],
]


def named(step):
    """(case name or None, step)."""
    return step if isinstance(step, tuple) else (None, step)


def seed(w):
    store = ds.Store(os.path.join(w, "local", "owner-queue"), actor="seed")
    store.set("items", "Tq2", {"kind": "task", "title": "Shorten the status page", "status": "open"}, if_version=0)
    store.set("items", "Tq7", {"kind": "decision", "title": "Not a task", "status": "open"}, if_version=0)
    store.set("items", "Dq3", {"kind": "decision", "title": "Release notes", "status": "answered",
                               "answer": "We will keep the release notes in the changelog folder, not in the wiki.", "answered_at": "2026-01-14T11:00:00Z"}, if_version=0)
    store.set("questions", "Qr4", {"title": "Where do the notes go?", "status": "answered", "answer": "They go in the changelog folder, one file per change, always.",
                                   "answered_at": "2026-01-16T13:00:00Z"}, if_version=0)
    store.set("questions", "Qs1", {"title": "A short one", "status": "answered", "answer": "Yes.", "answered_at": "2026-01-16T13:10:00Z"}, if_version=0)
    files = {
        "local/owner-queue-archive/pruned.jsonl": json.dumps({"collection": "items", "id": "Dp5", "data": {
            "answer": "Ship the pruned decision as written, with no extra review step.", "answered_at": "2026-01-09T08:00:00Z", "status": "answered"}}) + "\n",
        "local/il/.trusty-mpm/datg/state.json": json.dumps({"tasks": [{"id": "ar-Tzz91"}, {"id": "ar-Tyy81"}]}) + "\n",
        "inbox/mcp-messages.jsonl": "".join(json.dumps(r) + "\n" for r in (
            {"id": "0123456789ab", "sender": "someone", "text": "keep gate logs in the scratch folder only", "ts": "2026-01-12T11:00:00Z"},
            {"id": "abcdef123456", "sender": "Codex", "text": "Owner says: keep gate logs in the scratch folder only.", "ts": "2026-01-12T11:00:00Z"})),
        "transcripts-src/" + S1 + ".jsonl": transcript(),
        "projects/demo/docs/adr/0003-keep-gates.md": "# 0003. Keep gates small\n\n- **Status:** Accepted\n- **Date:** 2026-01-02\n\n## Context\n\nSynthetic.\n",
        "projects/demo/docs/adr/0009-not-an-adr.md": "Just some notes, not in the ADR format.\n",
        "repo/.keep": "",
        "home/.keep": "",
    }
    with open(os.path.join(CHECKOUT, "schemas", "dashboard", "instructions.schema.json"), encoding="utf-8") as f:
        files["schemas/dashboard/instructions.schema.json"] = HARD_CODED.sub("the owner", SCHEMA_NOTE.sub("", f.read()))   # descriptions only
    for rel, body in files.items():
        p = os.path.join(w, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as f:
            f.write(body)


def snapshot(w):
    out = {}
    for d, _, names in os.walk(w):
        for n in names:
            p = os.path.join(d, n)
            rel = os.path.relpath(p, w)
            if n == ".lock" or rel.startswith("transcripts/"):
                continue
            with open(p, encoding="utf-8") as f:
                out[rel] = f.read()
    return dict(sorted(out.items()))


def scrub(text, w, proj):
    return HARD_CODED.sub(OWNER, text.replace(proj, "{PROJ}").replace(w, "<W>"))


def main():
    w = tempfile.mkdtemp(prefix="instr-")
    try:
        seed(w)
        initial = snapshot(w)
        proj = re.sub(r"[/.]", "-", w)
        os.makedirs(os.path.join(w, "transcripts", proj))
        shutil.copy(os.path.join(w, "transcripts-src", S1 + ".jsonl"), os.path.join(w, "transcripts", proj, S1 + ".jsonl"))
        iv.now_iso = lambda: NOW
        iv.REPO = w
        dsch.SCHEMA_DIR = os.path.join(w, "schemas", "dashboard")
        ins.Ctx._registered = staticmethod(lambda: [{"name": "demo", "path": os.path.join(w, "projects", "demo")}, {"name": "nopath", "path": None}])
        os.environ.update({"DASHBOARD_ROOT": os.path.join(w, "local", "owner-queue"), "INSTRUCTIONS_TRANSCRIPTS": os.path.join(w, "transcripts"),
                           "INSTRUCTIONS_INBOX": os.path.join(w, "inbox", "mcp-messages.jsonl"), "ARCHITECT_REPO": os.path.join(w, "repo"),
                           "HOME": os.path.join(w, "home")})
        for k in ("INSTRUCTIONS_DIR", "DASHBOARD_FORMAT", "DASHBOARD_SCHEMA", "DASHBOARD_ACTOR"):
            os.environ.pop(k, None)
        results = []
        for _, step in map(named, STEPS):
            if isinstance(step, dict):
                if "write" in step:
                    p = os.path.join(w, step["write"])   # the page's click: a store update, recorded as the file it leaves
                    coll, doc_id = step["write"].split("/")[-2:]
                    ds.Store(os.path.join(w, "local", "owner-queue"), actor="page").update(coll, doc_id[:-5], step["patch"])
                    with open(p, encoding="utf-8") as f:
                        body = f.read()
                    results.append({"write": step["write"], "content": scrub(body, w, proj)})
                elif "remove" in step:
                    os.remove(os.path.join(w, step["remove"].replace("{PROJ}", proj)))
                    results.append(step)
                elif "copy" in step:
                    shutil.copy(os.path.join(w, step["copy"]), os.path.join(w, step["to"].replace("{PROJ}", proj)))
                    results.append(step)
                else:
                    results.append({"line": scrub(intake.line(ins.Ctx()), w, proj)})
                continue
            argv = [a.replace("<W>", w) for a in step]
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = ins.main(argv)
            results.append({"argv": step, "code": code or 0, "stdout": scrub(out.getvalue(), w, proj), "stderr": scrub(err.getvalue(), w, proj)})
        vectors = {
            "normalize": [[s, iv.normalize(s)] for s in ("  a\tb\n c ", "Ｆｕｌｌ－ｗｉｄｔｈ ﬁ", "x y z", "")],
            "quote_in_turn": [[q, t, list(iv.quote_in_turn(q, t))] for q, t in (
                ("run the lint", "please run the lint gate"), ("run the lin", "please run the lint gate now ok"),
                ("lint gate", "lint gate"), ("ab", "ab cd"), ("the gate ... push", "the gate before every push"),
                ("push ... the gate", "the gate before every push"), ("…", "x"), ("", "x"), ("gate.", "the gate. done here now"),
                ("before every", "beforeevery push before every gate"), ("ﬁle the report now", "file the report now"))],
            "parse_ts": [[s, (lambda p: None if p is None else [int(p[0].timestamp() * 1000), p[1]])(iv.parse_ts(s))] for s in (
                "2026-01-10T09:00:00Z", "2026-01-10T09:00:00.1239Z", "2026-01-10T09:00:00.29Z", "2026-01-10 09:00:00Z", "", "2026-01-10T09:00Z")],
            "ts_equal": [[a, b, iv.ts_equal(a, b)] for a, b in (
                ("2026-01-10T09:00:00.123Z", "2026-01-10T09:00:00Z"), ("2026-01-10T09:00:00.123Z", "2026-01-10T09:00:00.124Z"), ("x", "x"))],
            "sha256": [[q, iv.quote_sha256(q)] for q in ("Run  the lint\tgate", "ﬁ")],
        }
        goldens = {"now": NOW, "owner": OWNER, "s1": S1, "initial": {k: scrub(v, w, proj) for k, v in initial.items()},
                   "projects": [["demo", "<W>/projects/demo"], ["nopath", None]], "steps": results,
                   "final": {k: scrub(v, w, proj) for k, v in snapshot(w).items()}, "vectors": vectors}
        with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "goldens.json"), "w", encoding="utf-8") as f:
            json.dump(goldens, f, ensure_ascii=False, indent=1)
            f.write("\n")
    finally:
        shutil.rmtree(w)


if LIST:
    print(json.dumps([named(step) for step in STEPS]))
else:
    main()
