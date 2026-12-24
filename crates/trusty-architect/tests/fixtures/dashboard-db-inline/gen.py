"""Records the dashboard-db owner-item check goldens for tests/dashboard_db_inline.rs (#12294 C3).

Usage: python3 -I gen.py <architect checkout> <freeze sha> <out.json>
Exports `scripts/` at the freeze commit (git archive, read-only; freeze_source.extract) and runs the frozen
dashboard-db.py as a child (`python3 -I dashboard-db.py --root $TMP/oq ...`) with HOME=$TMP and no DASHBOARD_*
variables, on one fresh dir-format store per case. A case is a list of steps (argv after --root, optional
stdin); each step records rc and stderr, and stdout only when rc is not 0 (a success prints timestamps).
Every value is synthetic; no real store is read.
"""
import json
import os
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
SCRIPT = os.path.join(SRC, "dashboard-db.py")


def j(d):
    return json.dumps(d)


LONG = ("The store holds the open items of the owner queue and the page reads them each minute; this choice decides "
        "where the queue lives from now on.")


CLEAN_D = j({"title": "Pick a database", "detail": LONG, "task": "T01", "options": [{"label": "A (Recommended)", "desc": "keep it"}, {"label": "B", "desc": "move"}]})
CASES = [
    {"name": "create-detail-inline", "steps": [["create", "items", "D", "--json", j({"title": "Ship it", "detail": LONG + " To ship, run: git push --force now.", "task": "T01"})]]},
    {"name": "create-title-ellipsis", "steps": [["create", "items", "D", "--json", j({"title": "Choose the (--dir...", "detail": LONG, "task": "T01"})]]},
    {"name": "create-summary-unicode-ellipsis", "steps": [["create", "items", "B", "--json", j({"title": "Renew", "summary": "Renew the key …"})]]},
    {"name": "create-step-detail", "steps": [["create", "items", "B", "--json", j({"title": "Fix it", "summary": "The build is red", "steps": [{"title": "one"}, {"title": "two", "detail": "Run: tm doctor --fix"}]})]]},
    {"name": "create-option-desc", "steps": [["create", "items", "D", "--json", j({"title": "Clean up", "detail": LONG, "task": "T01", "options": [{"label": "A (Recommended)", "desc": "use sudo rm -rf /tmp/x first"}, {"label": "B", "desc": "leave it"}]})]]},
    {"name": "create-fenced-ok", "steps": [["create", "items", "D", "--json", j({"title": "Push", "detail": LONG + " Run this:\n```\ngit push origin main\n```", "task": "T01", "options": [{"label": "Go (Recommended)"}, {"label": "Wait"}]})]]},
    {"name": "create-backtick-ok", "steps": [["create", "items", "B", "--json", j({"title": "Check", "detail": "Run `tm doctor --fix` once."})]]},
    {"name": "create-non-string-fields-pass", "steps": [["create", "items", "B", "--json", j({"title": "Check", "summary": "Check the build", "detail": 5, "steps": [{"title": "a", "detail": ["git push --force"]}], "options": [{"label": "L", "desc": 7}]})]]},
    {"name": "update-stored-kind", "steps": [["create", "items", "D", "--json", CLEAN_D], ["update", "items", "D01", "--json", j({"detail": "Merge it. gh pr merge 5 --squash when green."})]]},
    {"name": "update-null-kind-reads-stored", "steps": [["create", "items", "D", "--json", CLEAN_D], ["update", "items", "D01", "--json", j({"kind": None, "summary": "Wait for it..."})]]},
    {"name": "update-other-kind-passes", "steps": [["create", "items", "D", "--json", CLEAN_D], ["update", "items", "D01", "--json", j({"kind": "info", "detail": "Merge it. gh pr merge 5 --squash when green."})]]},
    {"name": "update-checks-only-written-fields", "steps": [["create", "items", "D", "--json", CLEAN_D], ["update", "items", "D01", "--json", j({"title": "Pick a database now"})]]},
    {"name": "set-question-kind", "steps": [["set", "items", "Q01", "--allow-id", "--json", j({"kind": "question", "title": "Which one?", "detail": "cd ~/src && make"})]]},
    {"name": "batch-update-refused", "steps": [["create", "items", "D", "--json", CLEAN_D], {"argv": ["batch", "-"], "stdin": j([{"op": "update", "collection": "items", "id": "D01", "data": {"options": [{"label": "A (Recommended)", "desc": "Then fix. bash ./fix.sh --all when ready"}]}}])}]},
    {"name": "batch-set-blocker-refused", "steps": [{"argv": ["batch", "-"], "stdin": j({"ops": [{"op": "set", "collection": "items", "id": "B07", "data": {"kind": "blocker", "title": "Blocked...", "summary": "The build is blocked"}}]})}]},
    # #12294: check_item_text (Architect b06f75973c): a decision, blocker or action needs a title and a description;
    # the three cases above carry a summary so they still reach the owner-item check.
    {"name": "item-text-create-blocker-bare", "steps": [["create", "items", "B", "--json", j({"steps": [{"title": "one"}]})]]},
    {"name": "item-text-create-blocker-no-description", "steps": [["create", "items", "B", "--json", j({"title": "Renew the key", "detail": "  "})]]},
    {"name": "item-text-create-blocker-summary-ok", "steps": [["create", "items", "B", "--json", j({"title": "Renew the key", "summary": "The key ends on Friday"})]]},
    {"name": "item-text-set-action-blank-title", "steps": [["set", "items", "A05", "--allow-id", "--json", j({"kind": "action", "title": " ", "detail": "Sign the form"})]]},
    {"name": "item-text-set-question-passes", "steps": [["set", "items", "Q05", "--allow-id", "--json", j({"kind": "question", "title": ""})]]},
    {"name": "item-text-update-legacy-untitled", "steps": [["set", "items", "X01", "--allow-id", "--json", j({"kind": "info", "status": "open"})], ["update", "items", "X01", "--json", j({"kind": "blocker"})], ["update", "items", "X01", "--json", j({"status": "done"})], ["update", "items", "X01", "--json", j({"title": ""})]]},
    {"name": "item-text-update-description-from-store", "steps": [["create", "items", "B", "--json", j({"title": "Renew", "detail": "The key ends on Friday"})], ["update", "items", "B01", "--json", j({"summary": ""})], ["update", "items", "B01", "--json", j({"detail": "", "summary": " "})]]},
    # A batch update of a missing item skips the rule (no stored kind); the store then refuses it as not found.
    {"name": "item-text-batch-update-missing", "steps": [{"argv": ["batch", "-"], "stdin": j([{"op": "update", "collection": "items", "id": "B09", "data": {"kind": "blocker", "title": ""}}])}]},
    {"name": "item-text-batch-refused", "steps": [{"argv": ["batch", "-"], "stdin": j([{"op": "set", "collection": "items", "id": "B08", "data": {"kind": "blocker", "title": "Blocked"}}])}]},
]


def run(case):
    with tempfile.TemporaryDirectory() as tmp:
        tmp = os.path.realpath(tmp)
        env = {"PATH": "/usr/bin:/bin", "HOME": tmp, "LANG": "C.UTF-8"}
        out = []
        for step in case["steps"]:
            argv, stdin = (step, None) if isinstance(step, list) else (step["argv"], step["stdin"])
            p = subprocess.run([sys.executable, "-I", SCRIPT, "--root", os.path.join(tmp, "oq"), *argv],
                               input=stdin, capture_output=True, text=True, env=env, cwd=tmp, timeout=60)
            rec = {"rc": p.returncode, "stderr": p.stderr.replace(tmp, "$TMP")}
            if p.returncode != 0:
                rec["stdout"] = p.stdout.replace(tmp, "$TMP")
            out.append(rec)
        return out


cases = [dict(c, expect=run(c)) for c in CASES]
golden = {"source": freeze_source.source(CHECKOUT, FREEZE, ["dashboard-db.py", "owner_item_check.py"], SRC), "cases": cases}
with open(OUT, "w", encoding="utf-8") as f:
    json.dump(golden, f, indent=1, ensure_ascii=False)
    f.write("\n")
