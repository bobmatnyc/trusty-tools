"""Regenerate the build goldens from the frozen Python (#12284).

Usage: python3 -I gen.py <architect>/scripts
Writes pipeline/*.expected.json, context/expected.json and cancel/expected.json.
The owner label the scripts hard-code is written as "Owner" (the Rust side takes it as input).
"""
import json
import os
import re
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, sys.argv[1])
os.environ["DASHBOARD_FORMAT"] = "dir"
import build_context  # noqa: E402
import build_pipeline  # noqa: E402
import dashboard_cancel  # noqa: E402
import dashboard_store  # noqa: E402


def owner_neutral(text):
    """The owner label and the gate host's name the script hard-codes, as the port's test inputs."""
    text = re.sub(r'"[A-Z][a-z]+: (?=[DAB][0-9])', '"Owner: ', text)
    return re.sub(r"\b[A-Z]{3} (?=evo-)", "GATE ", text)


def pipeline():
    d = os.path.join(HERE, "pipeline")
    for name in sorted(os.listdir(d)):
        if not name.endswith(".input.json"):
            continue
        a = json.load(open(os.path.join(d, name)))
        out = build_pipeline.pipeline(a["now"], a["since"], a["rows"], a["events"], a["ext"])
        with open(os.path.join(d, name.replace(".input.", ".expected.")), "w") as f:
            f.write(owner_neutral(json.dumps(out)) + "\n")


def context():
    d = os.path.join(HERE, "context")
    cases = json.load(open(os.path.join(d, "cases.json")))
    out = []
    for c in cases:
        metas = c["metas"]
        root = os.path.join(d, "store")

        def discover(projects, sched, arch, metas=metas):
            if isinstance(metas, str):
                raise RuntimeError(metas)
            return [{"session": s, "state_path": os.path.join(d, p)} for s, p in metas]
        build_context.dashboard_il.discover = discover
        store = dashboard_store.Store(os.path.join(d, c.get("store", "store")))
        r = build_context.read(store, None, {}, None, 0)
        out.append({"name": c["name"], "out": json.dumps(r).replace(d, "<ROOT>")})
    with open(os.path.join(d, "expected.json"), "w") as f:
        json.dump(out, f, indent=1)
        f.write("\n")


class Srv:
    pass


def cancel():
    d = os.path.join(HERE, "cancel")
    cases = json.load(open(os.path.join(d, "cases.json")))
    items = cases["items"]
    out = []
    for c in cases["cases"]:
        inbox = tempfile.mkdtemp()
        srv = Srv()
        srv.config, srv.server_address, srv.inbox = {"mode": "architect"}, ("127.0.0.1", 1), inbox
        srv.secrets = Srv()
        srv.secrets.token = "t"
        srv.build_lookup = lambda: items
        srv.cancel_run = lambda repo, rid, c=c: (c["gh_ok"], c["gh_detail"])
        got = {}

        class H:
            server, command, headers = srv, "POST", {"Origin": "http://127.0.0.1:1"}

            def _err(self, status, code, msg):
                got.update(status=status, body={"error": msg, "code": code})

            def _send(self, status, body):
                got.update(status=status, body=body)
        dashboard_cancel.dsec.refusal = lambda *a: None
        dashboard_cancel.dsec._body = lambda h, c=c: c["body"]
        dashboard_cancel.handle(H(), ["cancel"], None, None)
        log = os.path.join(inbox, dashboard_cancel.LOG)
        rows = [json.loads(x) for x in open(log)] if os.path.exists(log) else []
        for r in rows:
            r["ts"] = "<TS>"
        out.append({"name": c["name"], "status": got["status"], "body": json.dumps(got["body"]), "audit": [json.dumps(r) for r in rows]})
    with open(os.path.join(d, "expected.json"), "w") as f:
        json.dump(out, f, indent=1)
        f.write("\n")


pipeline()
context()
cancel()
