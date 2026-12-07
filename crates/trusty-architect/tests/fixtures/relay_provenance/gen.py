"""Records the `relay_provenance.py` golden for tests/relay_parity.rs (#12298).

Run: python3 -I gen.py <Architect checkout> <freeze commit> > golden.json
Exports the Architect's scripts/ at the freeze commit (freeze_source.extract). Per case, copies them
to `<tmp>/checkout/scripts`, writes the case's SYNTHETIC files (dashboard store documents, ledgers)
under `<tmp>`, and runs the frozen script as `python3 -I -X utf8 -B <tmp>/checkout/scripts/
relay_provenance.py <args>` with cwd `<tmp>/work` and an environment of PATH, LC_ALL, LANG and the
case's variables (`{tmp}` stands for the temp dir). Every text is made up.
The golden keeps, per case: the args, the environment, the files, stdout, stderr, the exit code and
the log file's text (null when no log was written). Three narrow rewrites, each asserted:
- an exit-1 run's stderr is a traceback naming temp paths and line numbers; only its last line,
  `<class>: <message>`, is kept;
- each log line's `at` (the clock) is replaced by AT;
- the temp dir in stderr (a log write error names its path) is replaced by `{tmp}`.
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1:3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
AT = "2000-01-01T00:00:00Z"
AT_LINE = re.compile(r'^\{"at": "\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z", ')
BASE_ENV = {"DASHBOARD_ROOT": "{tmp}/store", "ARCHITECT_RELAY_LOG": "{tmp}/log/relay.jsonl",
            "IL_SCHEDULE": "{tmp}/none/il-schedule.json", "ARCHITECT_IL": "{tmp}/none/il"}
LOG = "log/relay.jsonl"


def doc(coll, doc_id, data, root="store"):
    """One dashboard document file: `<root>/<coll>/<id>.json`."""
    text = data if isinstance(data, str) else json.dumps(data, ensure_ascii=False)
    return {f"{root}/{coll}/{doc_id}.json": text}


def files(*parts):
    out = {}
    for p in parts:
        out.update(p)
    return out


def check(text):
    return ["check", "sess-a", text]


TURN = "please move the blue widget to the second shelf before noon"
ITEM = doc("items", "D42", {"answer": TURN, "answer_note": "Relayed 10:00Z: move it", "version": 3})
LBL = 'User ruling (Ada): '
CITE = ' (owner turn: dashboard D42)'
OK = LBL + '"move the blue widget"' + CITE

# name, args, files, env overrides (None unsets), dirs to create
CASES = [
    ("usage-no-args", [], {}, {}, []),
    ("usage-help", ["--help"], {}, {}, []),
    ("usage-wrong-verb", ["verify", "sess-a", "text"], {}, {}, []),
    ("usage-empty-session", ["check", "", "text"], {}, {}, []),
    ("usage-empty-text", ["check", "sess-a", ""], {}, {}, []),
    ("usage-extra-arg", ["check", "sess-a", "text", "more"], {}, {}, []),
    ("no-label-passes", check("Architect note: the shelf is clear."), {}, {}, []),
    ("claim-other-spelling", check("Per the owner decision: move it."), ITEM, {}, []),
    ("claim-lowercase-label", check('user ruling (Ada): "move the blue widget"' + CITE), ITEM, {}, []),
    ("claim-plural-caseless", check("OWNER RULINGS say move it"), {}, {}, []),
    ("lead-text-refused", check("I think so. " + OK), ITEM, {}, []),
    ("lead-marker-passes", check("[relay to pm Architect 09:4xZ] " + OK), ITEM, {}, []),
    ("lead-architect-label-passes", check("Architect answer: yes. " + OK), ITEM, {}, []),
    ("slot-directive-refused", check('User ruling (Ada says do it): "move the blue widget"' + CITE), ITEM,
     {}, []),
    ("slot-too-long-is-a-claim", check('User instruction (Ada, 2026-01-02, 09:30Z, ~10:4x, 01-02, '
                                       '2026-01-02T09:30Z, D42): "move the blue widget"' + CITE), ITEM, {}, []),
    ("slot-time-without-z-refused", check('User instruction (Ada, 2026-01-02, 09:30Z, ~10:4x, 01-02): '
                              '"move the blue widget"' + CITE), ITEM, {}, []),
    ("slot-ids-pass", check('User ruling (Ada; 2026-01-02T09:30:05Z/D42+S1a:D42 ab-C3f): '
                            '"move the blue widget"' + CITE), ITEM, {}, []),
    ("slot-words-pass", check('User ruling (#123 via Bea voice superseded): '
                              '"move the blue widget"' + CITE), ITEM, {}, []),
    ("slot-digit-free-id-refused", check('User ruling (Ada xy-Cde): "move the blue widget"' + CITE), ITEM,
     {}, []),
    ("slot-via-lowercase-refused", check('User ruling (via ada): "move the blue widget"' + CITE), ITEM, {}, []),
    ("slot-four-names-refused", check('User ruling (Ada Bea Cy Dee): "move the blue widget"' + CITE),
     ITEM, {}, []),
    ("slot-name-shapes-pass", check("User ruling (Jean-Luc O'Neil Ana.): \"move the blue widget\"" + CITE),
     ITEM, {}, []),
    ("no-quote-refused", check(LBL + "move the blue widget" + CITE), ITEM, {}, []),
    ("no-cite-refused", check(LBL + '"move the blue widget"'), ITEM, {}, []),
    ("text-after-cite-refused", check(OK + " and also paint it"), ITEM, {}, []),
    ("tail-punctuation-passes", check(OK + " .;-"), ITEM, {}, []),
    ("next-label-after-cite-passes", check(OK + " Architect note: done soon."), ITEM, {}, []),
    ("palace-cite-refused", check(LBL + '"move the blue widget" (owner turn: Palace drawer-1)'), {}, {}, []),
    ("bad-cite-form-refused", check(LBL + '"move the blue widget" (owner turn: email 2026-01-02)'), {}, {},
     []),
    ("chat-cite-crashes", check(LBL + '"move the blue widget" (owner turn: chat 2026-01-02T09:30Z)'), {},
     {}, []),
    ("chat-cite-seconds-crashes", check(LBL + '"move it" (owner turn: chat 2026-01-02T09:30:15Z)'), {}, {},
     []),
    ("dashboard-no-document", check(OK), {}, {}, []),
    ("dashboard-answer-passes", check(OK), ITEM, {}, []),
    ("answer-note-not-owner", check(LBL + '"Relayed 10:00Z: move it"' + CITE), ITEM, {}, []),
    ("only-answer-note", check(OK), doc("items", "D42", {"answer_note": TURN, "answer": "  "}), {}, []),
    ("item-notes-pass", check(LBL + '"paint the frame green today" "label every drawer neatly" '
                              '"sweep under the bench please"' + CITE),
     doc("items", "D42", {"cancel_note": "paint the frame green today",
                          "wont_do": {"note": "label every drawer neatly"},
                          "feedback": {"note": "sweep under the bench please"}, "steer_requests": "x"}),
     {}, []),
    ("item-steer-passes", check(LBL + '"water the plants twice"' + CITE),
     doc("items", "D42", {"steer_requests": [{"text": "water the plants twice"}, "skip", {"text": 5}],
                          "wont_do": "plain"}), {}, []),
    ("il-steer-passes", check(LBL + '"keep the lamp on tonight"' + CITE),
     doc("il_steers", "D42", {"text": "keep the lamp on tonight"}), {}, []),
    ("session-command-passes", check(LBL + '"stop the night job now"' + CITE),
     doc("sessions", "D42", {"command": {"text": "x", "note": "stop the night job now"}}), {}, []),
    ("goal-done-note-passes", check(LBL + '"the garden fence is finished"' + CITE),
     doc("goals", "D42", {"done_note": "the garden fence is finished"}), {}, []),
    ("quote-not-in", check(LBL + '"move the red widget"' + CITE), ITEM, {}, []),
    ("quote-word-boundary", check(LBL + '"no"' + CITE), doc("items", "D42", {"answer": "now"}), {}, []),
    ("short-quote-refused", check(LBL + '"blue widget"' + CITE), ITEM, {}, []),
    ("short-quote-whole-turn", check(LBL + '"Yes, go"' + CITE), doc("items", "D42", {"answer": "yes, go!"}),
     {}, []),
    ("ellipsis-passes", check(LBL + '"please move ... second shelf"' + CITE), ITEM, {}, []),
    ("ellipsis-negation-refused", check(LBL + '"please do ... the second shelf"' + CITE),
     doc("items", "D42", {"answer": "please do not use the second shelf"}), {}, []),
    ("ellipsis-contraction-split-passes", check(LBL + '"we can … this week"' + CITE),
     doc("items", "D42", {"answer": "we can’t finish this week"}), {}, []),
    ("ellipsis-later-clean-placement", check(LBL + '"go ... home now"' + CITE),
     doc("items", "D42", {"answer": "go not here, go home now"}), {}, []),
    ("quote-pair-gap-negation", check(LBL + '"please do it now" "on the second shelf"' + CITE),
     doc("items", "D42", {"answer": "please do it now but not on the second shelf at all"}), {}, []),
    ("quote-pair-separate-turns", check(LBL + '"paint the frame green today" "move the blue widget"' + CITE),
     doc("items", "D42", {"answer": TURN, "cancel_note": "paint the frame green today"}), {}, []),
    ("quote-pair-joined-by-ellipsis", check(LBL + '"move the blue" ... "widget to the second"' + CITE), ITEM,
     {}, []),
    ("nfkc-and-case-fold", check(LBL + '"ＭＯＶＥ the Blue   widget"' + CITE), ITEM, {}, []),
    ("casefold-sharp-s", check(LBL + '"the STRASSE gate is shut"' + CITE),
     doc("items", "D42", {"answer": "the straße gate is shut"}), {}, []),
    ("curly-quotes-in-relay", check("User ruling (Ada): “move the blue widget”" + CITE), ITEM, {}, []),
    ("curly-apostrophe-in-turn", check(LBL + '"don\'t touch the red crate"' + CITE),
     doc("items", "D42", {"answer": "Don’t touch the red crate"}), {}, []),
    ("long-quote-cut-at-60", check(LBL + '"' + "a very long quote " * 6 + '"' + CITE), ITEM, {}, []),
    ("qualified-own-sid", check(LBL + '"move the blue widget" (owner turn: dashboard S1a:D42)'),
     files(ITEM, doc("meta", "state", {"session_id": "S1a"})), {}, []),
    ("qualified-other-sid", check(LBL + '"move the blue widget" (owner turn: dashboard S2b:D42)'),
     files(ITEM, doc("meta", "state", {"session_id": "S1a"})), {}, []),
    ("qualified-unknown-store", check(LBL + '"move the blue widget" (owner turn: dashboard S2b:D42)'),
     ITEM, {}, []),
    ("default-root-is-s14", check(LBL + '"move the blue widget" (owner turn: dashboard S1a:D42)'),
     doc("items", "D42", {"answer": TURN}, root="checkout/local/owner-queue"), {"DASHBOARD_ROOT": None}, []),
    ("default-root-own-sid", check(LBL + '"move the blue widget" (owner turn: dashboard S14:D42)'),
     doc("items", "D42", {"answer": TURN}, root="checkout/local/owner-queue"), {"DASHBOARD_ROOT": None}, []),
    ("alias-rule-resolves", check(LBL + '"move the blue widget" (owner turn: dashboard A4c)'),
     files(doc("items", "B4c", {"answer": TURN}),
           doc("meta", "id-aliases", {"rules": [{"from": "A", "to": "B"}, {"from": "x", "to": "C"}]})), {}, []),
    ("alias-own-document-wins", check(LBL + '"move the blue widget" (owner turn: dashboard A4c)'),
     files(doc("items", "A4c", {"answer": TURN}), doc("items", "B4c", {"answer": "other words here"}),
           doc("meta", "id-aliases", {"rules": [{"from": "A", "to": "B"}]})), {}, []),
    ("document-corrupt-skipped", check(OK), files(doc("items", "D42", "{not json"),
                                                  doc("goals", "D42", {"done_note": TURN})), {}, []),
    ("document-not-object", check(OK), doc("items", "D42", '["move the blue widget"]'), {}, []),
    ("document-bom-skipped", check(OK), doc("items", "D42", "\ufeff" + json.dumps({"answer": TURN})), {}, []),
    ("jsonl-beside-dir-skipped", check(OK), files(ITEM, {"store/items.jsonl": ""}), {}, []),
    ("duplicate-key-last-wins", check(OK), doc("items", "D42", '{"answer": "x", "answer": "' + TURN + '"}'),
     {}, []),
    ("two-labels-pass", check(OK + " Architect answer: next. User instruction (Bea): "
                              '"second shelf"' + CITE), ITEM, {}, []),
    ("second-label-refused", check(OK + ' User instruction (Bea): "the third shelf"' + CITE), ITEM, {}, []),
    ("bad-dashboard-format", check(OK), ITEM, {"DASHBOARD_FORMAT": "csv"}, []),
    ("bad-dashboard-schema", check(OK), ITEM, {"DASHBOARD_SCHEMA": "strict"}, []),
    ("default-log-path", check(OK), ITEM, {"ARCHITECT_RELAY_LOG": None}, []),
    ("log-dir-is-a-file", check(OK), files(ITEM, {"afile": "x"}), {"ARCHITECT_RELAY_LOG": "{tmp}/afile/r.jsonl"},
     []),
    ("log-path-is-a-dir", check(OK), ITEM, {"ARCHITECT_RELAY_LOG": "{tmp}/logdir"}, ["logdir"]),
    ("log-path-bare-name", check(OK), ITEM, {"ARCHITECT_RELAY_LOG": "relay.jsonl"}, []),
]


def run_case(name, args, case_files, env_over, dirs):
    tmp = tempfile.mkdtemp()
    shutil.copytree(SRC, os.path.join(tmp, "checkout", "scripts"))
    os.makedirs(os.path.join(tmp, "work"))
    for rel, text in case_files.items():
        path = os.path.join(tmp, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as f:
            f.write(text.encode("utf-8"))
    for d in dirs:
        os.makedirs(os.path.join(tmp, d))
    env_spec = dict(BASE_ENV)
    for k, v in env_over.items():
        if v is None:
            env_spec.pop(k, None)
        else:
            env_spec[k] = v
    env = {"PATH": "/usr/bin:/bin", "LC_ALL": "en_US.UTF-8", "LANG": "en_US.UTF-8"}
    env.update({k: v.replace("{tmp}", tmp) for k, v in env_spec.items()})
    script = os.path.join(tmp, "checkout", "scripts", "relay_provenance.py")
    p = subprocess.run([sys.executable, "-I", "-X", "utf8", "-B", script, *args], env=env,
                       cwd=os.path.join(tmp, "work"), capture_output=True, timeout=60)
    stderr = p.stderr.decode("utf-8")
    if p.returncode == 1:
        assert stderr.startswith("Traceback (most recent call last):\n"), (name, stderr)
        stderr = stderr.rstrip("\n").split("\n")[-1] + "\n"
    stderr = stderr.replace(tmp, "{tmp}")
    log_rel = LOG
    if "ARCHITECT_RELAY_LOG" in env_over:
        v = env_over["ARCHITECT_RELAY_LOG"]
        log_rel = ("checkout/inbox/relay-provenance.jsonl" if v is None else
                   "work/relay.jsonl" if v == "relay.jsonl" else None)
    log = None
    if log_rel and os.path.isfile(os.path.join(tmp, log_rel)):
        lines = []
        with open(os.path.join(tmp, log_rel), encoding="utf-8") as f:
            for line in f.read().splitlines(keepends=True):
                fixed, n = AT_LINE.subn('{"at": "' + AT + '", ', line)
                assert n == 1, (name, line)
                lines.append(fixed)
        log = "".join(lines)
    out = {"name": name, "args": args, "env": env_spec, "files": case_files, "dirs": dirs,
           "log_file": log_rel, "stdout": p.stdout.decode("utf-8"), "stderr": stderr,
           "exit": p.returncode, "log": log}
    shutil.rmtree(tmp)
    assert tmp not in json.dumps(out, ensure_ascii=False), name
    return out


def main():
    names = [c[0] for c in CASES]
    assert len(names) == len(set(names))
    cases = [run_case(*c) for c in CASES]
    ran = ["relay_provenance.py", "relay_supersession.py", "pending_hook_dedupe.py", "dashboard_qual.py",
           "dashboard_store.py", "dashboard_il.py", "dashboard_jsonl.py", "dashboard_schema.py"]
    source = freeze_source.source(CHECKOUT, FREEZE, ran, SRC)
    json.dump({"source": source, "recorded_with": {"python": sys.version.split()[0]}, "at": AT,
               "cases": cases}, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(os.path.dirname(SRC))


main()
