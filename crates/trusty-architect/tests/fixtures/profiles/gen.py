"""Records the cli-profile.py / cli_profiles.py goldens for tests/profiles_parity.rs (#12285).

Usage: python3 gen.py <architect checkout> <freeze sha> > golden.json
Runs the scripts at the phase freeze commit (#12285: never the in-repo
python/ copy) and records them in the golden's `source` (freeze_source.py).
Copies this fixture directory to a temp root, fakes git and the auth checks
from fakes.json, and runs each case; ROOT in the output is the temp root.
"""
import contextlib, importlib.util, io, json, os, shutil, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402
CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
import cli_profiles as cp  # noqa: E402
spec = importlib.util.spec_from_file_location("cli_profile", os.path.join(SRC, "cli-profile.py"))
cli = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cli)
SOURCE = freeze_source.source(CHECKOUT, FREEZE, ["cli-profile.py"], SRC)   # before subprocess.run is faked
FAKES = json.load(open(os.path.join(HERE, "fakes.json")))
TMP = tempfile.mkdtemp()
ROOT = os.path.realpath(TMP)
shutil.copytree(os.path.join(HERE, "tree"), os.path.join(ROOT, "tree"))
PROJ = os.path.join(ROOT, "tree", "projects")
cp.PROJECTS_ROOT = PROJ
os.environ.clear()
os.environ.update({"HOME": os.path.join(ROOT, "tree", "hd"), "PATH": "/usr/bin:/bin", "GH_TOKEN": "t0", "KEEP": "1"})
EXECS = []


class R:
    def __init__(self, rc, out, err):
        self.returncode, self.stdout, self.stderr = rc, out, err


def fake_run(argv, **kw):
    if argv[0] == "git":
        rc, out, err = FAKES["git"].get(os.path.basename(argv[2]), [128, "", "fatal\n"])
        return R(rc, out, err)
    key = " ".join(argv)
    if argv[0] == "gh":
        key += "|" + os.path.basename((kw.get("env") or {}).get("GH_CONFIG_DIR", ""))
    row = FAKES["checks"].get(key, [1, "", ""])
    if row == "notfound":
        raise FileNotFoundError(argv[0])
    if row == "timeout":
        raise subprocess.TimeoutExpired(argv, 25)
    return R(*row)


def fake_exec(path, argv, env):
    EXECS.append({"path": path, "argv": argv, "env": {k: env.get(k) for k in sorted(env) if k != "PATH"}})


subprocess.run = fake_run
os.execvpe = fake_exec


def sub(s):
    return s.replace(ROOT, "ROOT")


CASES = [
    ["list"], ["list", "--json"], ["show", "alpha"], ["show", "a"], ["show", "tm-alpha-03"], ["show", "tm-b2"],
    ["show", "gh-example/alpha"], ["show", "acme"], ["show", "gamma"], ["show", "delta"], ["show", "nothing"],
    ["show", "--json", "beta"], ["show", "PROJ/gh-example/alpha"], ["show", "PROJ/acme/beta"], ["show", "PROJ/acme/gamma"],
    ["show", "--json", "PROJ/solo-owner/delta"], ["show", "x/y/z"],
    ["env", "alpha"], ["env", "gh-example/alpha", "--tool", "gh"], ["env", "beta", "--tool", "aws"],
    ["status"], ["status", "--json"], ["status", "--tool", "vercel"], ["status", "--tool", "nope"], ["status", "--tool", "aws"],
    ["login-cmd", "gh", "personal"], ["login-cmd", "neon", "main"], ["login-cmd", "vercel", "team"], ["login-cmd", "gh", "nope"],
    ["login-cmd", "nope", "x"],
    ["add", "aws", "dev", "--account", "Owner", "--orgs", "a,,b", "--value", "~/x"], ["add", "gh", "personal", "--account", "New"],
    ["add", "gh", "bad name!"], ["add", "aws", "x" * 65],
    ["rm", "gh", "personal"], ["rm", "neon", "old"], ["rm", "neon", "nope"],
    ["map", "beta", "gh", "work"], ["map-owner", "newowner", "neon", "main"], ["map", "x", "gh", "missing"], ["map", "-bad", "gh", "work"],
    ["unmap", "alpha", "neon"], ["unmap", "Acme", "gh", "--owner"], ["unmap", "alpha", "gh"],
    ["run", "alpha", "--", "neonctl", "projects", "list"], ["run", "gh-example/alpha", "--", "gh", "pr", "list"],
    ["run", "beta", "--tool", "neon", "--", "/opt/neonctl", "x"], ["run", "alpha"], ["run", "beta", "--", "vercel", "--", "ls"],
    [], ["bogus"], ["show"], ["-h"], ["show", "-h"], ["add", "-h"], ["--file"],
]


def one(argv, data_file="cli-profiles.json"):
    work = os.path.join(ROOT, "case")
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(work)
    path = os.path.join(work, "cli-profiles.json")
    src = os.path.join(HERE, data_file)
    if os.path.exists(src):
        shutil.copy(src, path)
    before = open(path).read() if os.path.exists(path) else None
    argv = [a.replace("PROJ", PROJ) for a in argv]
    full = (["--file", path] if argv[:1] != ["--file"] else []) + argv
    out, err = io.StringIO(), io.StringIO()
    del EXECS[:]
    with contextlib.redirect_stderr(err):
        try:
            rc = cli.main(full, out=out)
        except SystemExit as e:
            rc = e.code
    after = open(path).read() if os.path.exists(path) else None
    return {"argv": [sub(a) for a in argv], "file": data_file, "stdout": sub(out.getvalue()), "stderr": sub(err.getvalue()),
            "code": 0 if rc is None else rc, "written": None if after == before else sub(after),
            "exec": json.loads(sub(json.dumps(EXECS)))}


def main():
    sys.argv[0] = "cli-profile.py"
    cases = []
    real_stdout = sys.stdout
    for argv in CASES:
        buf = io.StringIO()
        sys.stdout = buf   # argparse -h prints to sys.stdout
        try:
            row = one(argv)
        finally:
            sys.stdout = real_stdout
        row["stdout"] = sub(buf.getvalue()) + row["stdout"]
        cases.append(row)
    for f in ("bare.json", "notools.json", "broken.json", "absent.json"):
        for argv in (["list"], ["add", "gh", "p1"]):
            buf = io.StringIO()
            sys.stdout = buf
            try:
                row = one(argv, f)
            finally:
                sys.stdout = real_stdout
            row["stdout"] = sub(buf.getvalue()) + row["stdout"]
            cases.append(row)
    snaps = []
    work = os.path.join(ROOT, "snap")
    os.makedirs(work)
    path = os.path.join(work, "cli-profiles.json")
    shutil.copy(os.path.join(HERE, "cli-profiles.json"), path)
    calls = [0]

    def counted(argv, **kw):
        if argv[0] != "git":
            calls[0] += 1
        return fake_run(argv, **kw)
    for now, refresh, edit in [(1000.0, False, False), (1030.0, False, True), (1040.0, True, False), (1101.0, False, False)]:
        if edit:
            d = json.load(open(path))
            d["projects"]["delta"] = {"gh": "work"}
            json.dump(d, open(path, "w"), indent=1)
        body = cp.snapshot(path, ttl=60, runner=counted, now=now, refresh=refresh)
        snaps.append({"now": now, "refresh": refresh, "edit": edit, "checks": calls[0], "body": sub(json.dumps(body))})
    print(json.dumps({"source": SOURCE, "cases": cases, "snapshot": snaps}, indent=1, ensure_ascii=False))
    shutil.rmtree(TMP)
    shutil.rmtree(os.path.dirname(SRC))


main()
