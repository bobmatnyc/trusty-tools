"""Record the answer-replay goldens from the Architect's Python server (#13516).

Usage: python3 -I record.py <architect checkout> <commit>
Writes expected.json beside this file.

Source: scripts/dashboard_store.py and scripts/dashboard-serve.py at <commit>, read by
`git show` into a temp dir outside this repo, plus the two stdlib-only modules the store
imports (dashboard_jsonl.py, dashboard_schema.py; a mock of them breaks the store's format
check). Every other module the server imports is replaced by a mock; the item routes use
none of them. The source record pins the commit and the blob id of all four scripts.

Run: the server binds 127.0.0.1 port 0 over an empty dir store with schemas off. The steps of
cases.json go to it over HTTP; the status and body of every step are recorded.

Why apart from ../serve/expected.json: the answer rule landed in c9f26e5264 (#13515); the W5b
freeze (de6a0707f5) lacks it. No line of the W5b golden changes.
"""
import ast, json, os, subprocess, sys, tempfile, threading, urllib.error, urllib.request
import importlib.util
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
CHECKOUT, COMMIT = sys.argv[1], sys.argv[2]
FILES = ("dashboard_store.py", "dashboard-serve.py", "dashboard_jsonl.py", "dashboard_schema.py")


def git(*args):
    return subprocess.run(["git", "-C", CHECKOUT, *args], check=True, capture_output=True).stdout


full = git("rev-parse", "--verify", COMMIT + "^{commit}").decode().strip()
src = tempfile.mkdtemp()
for f in FILES:
    with open(os.path.join(src, f), "wb") as fh:
        fh.write(git("show", f"{full}:scripts/{f}"))
sys.path.insert(0, src)
wanted = set()
for f in FILES:
    with open(os.path.join(src, f), encoding="utf-8") as fh:
        tree = ast.parse(fh.read())
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            wanted.update(a.name.split(".")[0] for a in node.names)
        elif isinstance(node, ast.ImportFrom) and node.module and not node.level:
            wanted.add(node.module.split(".")[0])
local = {"dashboard_store", "dashboard_jsonl", "dashboard_schema"}
for name in sorted(wanted - set(sys.stdlib_module_names) - local):
    sys.modules[name] = mock.MagicMock(name=name)
os.environ["DASHBOARD_FORMAT"] = "dir"
spec = importlib.util.spec_from_file_location("dashboard_serve", os.path.join(src, "dashboard-serve.py"))
serve = importlib.util.module_from_spec(spec)
spec.loader.exec_module(serve)
ds = serve.ds

root = tempfile.mkdtemp()
page = os.path.join(root, "index.html")
with open(page, "w") as fh:
    fh.write("<!doctype html><html><head><title>t</title></head><body></body></html>")
store = ds.Store(os.path.join(root, "store"), fmt="dir", schema_mode="off")
srv = serve.DashboardServer(0, store, page)
port = srv.server_address[1]
threading.Thread(target=srv.serve_forever, daemon=True).start()


def call(step):
    body = step.get("body")
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}{step['path']}", data=data, method=step["method"],
        headers={"Content-Type": "application/json", "Origin": f"http://127.0.0.1:{port}"})
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


out = []
with open(os.path.join(HERE, "cases.json"), encoding="utf-8") as fh:
    cases = json.load(fh)
for case in cases:
    steps = []
    for step in case["steps"]:
        status, raw = call(step)
        steps.append({"status": status, "body": json.loads(raw)})
    out.append({"name": case["name"], "steps": steps})
srv.shutdown()
srv.server_close()
golden = {
    "source": {
        "repo": "architect",
        "commit": full,
        "scripts_tree": git("rev-parse", f"{full}:scripts").decode().strip(),
        "scripts": {f: git("rev-parse", f"{full}:scripts/{f}").decode().strip() for f in FILES},
    },
    "cases": out,
}
text = json.dumps(golden, indent=1) + "\n"
for leak in ("/Users/", "/private/", "/var/", "/tmp/", root, src):
    assert leak not in text, f"path leak: {leak}"
with open(os.path.join(HERE, "expected.json"), "w", encoding="utf-8") as fh:
    fh.write(text)
print("recorded", len(out), "cases from", full)
