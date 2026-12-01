"""Records the db-ro goldens for tests/dbro_parity.rs (#12295 W3f-1).

Run: python3 -I gen_dbro.py <architect checkout> <freeze sha> > dbro.json
Exports scripts/ at the freeze commit (freeze_source.py) and runs the frozen db-ro.py through runner.py (its
`secrets` source stubbed: no Keychain read, HOLD D78) on synthetic worlds under one temp dir written as <W>.
PATH holds only <W>/bin, /usr/bin and /bin; <W>/bin has shell stand-ins for psql, neonctl and vercel that log
each call (never a password) to <W>/calls.log and answer from files in the world. Every host, role, password,
project and branch is made up. Each run records argv, stdout, stderr, the exit code and every file under <W>.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
RAN = ["db-ro.py", "cli_profiles.py"]
W_LEN = 72

PW = "s3cretPassw0rd"
URL = f"postgresql://app_ro:{PW}@ep-cool-river-123456-pooler.us-east-2.aws.example.tech/appdb?sslmode=require"

PSQL = r"""#!/bin/sh
echo "psql|$*|$PGHOST|$PGPORT|$PGUSER|$PGDATABASE|$PGSSLMODE|$PGOPTIONS|${DATABASE_URL-unset}|${PGPASSWORD:+pw}" >> <W>/calls.log
case "$*" in *" -c "*)
  if [ -f <W>/ro.fail ]; then echo "psql: error: password $PGPASSWORD rejected" >&2; exit 2; fi
  if [ -f <W>/ro.txt ]; then cat <W>/ro.txt; else echo on; fi
  exit 0;;
esac
cat > <W>/psql.in
if [ -f <W>/psql.fail ]; then printf 'psql:<stdin>:3: ERROR:  relation "nope" does not exist (%s)\n\n' "$PGPASSWORD" >&2; exit 3; fi
sed "s|<PW>|$PGPASSWORD|g" <W>/rows.csv
"""
NEONCTL = r"""#!/bin/sh
echo "neonctl|$*" >> <W>/calls.log
[ "$1" = "--profile" ] && shift 2
if [ -f <W>/neon.fail ]; then echo "neonctl: boom" >&2; exit 1; fi
case "$1" in
  connection-string) cat <W>/url.txt;;
  endpoints) cat <W>/endpoints.json;;
  branches) cat <W>/branches.json;;
esac
"""
VERCEL = r"""#!/bin/sh
echo "vercel|$1 $2 $4 $5 $6 $7 $8 $9" >> <W>/calls.log
[ -f <W>/vercel.fail ] && exit 1
cat <W>/vercel.env > "$3"
"""
SECRET = "#!/bin/sh\ncat <W>/secret.url 2>/dev/null\n"

BASE = {"bin/psql": PSQL, "bin/neonctl": NEONCTL, "bin/vercel": VERCEL, "secret.sh": SECRET, "url.txt": URL + "\n",
        "rows.csv": 'id,name\n1,alpha\n2,"b,eta ""q"""\n3,<PW>\n', "proj/.vercel/project.json": "{}\n",
        "endpoints.json": json.dumps({"endpoints": [{"id": "ep-cool-river-123456", "branch_id": "br-1",
                                                     "type": "read_write"}]}),
        "branches.json": json.dumps({"branches": [{"id": "br-0", "name": "dev"}, {"id": "br-1", "name": "main"}]})}

ENV = {"PATH": "<W>/bin:/usr/bin:/bin", "HOME": "<W>", "ARCHITECT_SECRET_CMD": "/bin/sh <W>/secret.sh",
       "DATABASE_URL": "postgres://should-not-pass@h/db"}

NEON = ["--source", "neon", "--neon-project", "proj-x", "--branch", "main"]
CHILD = ("echo \"u=$(printf %s \"$RO_URL\" | sed 's/:[^:@]*@/:PW@/')\"; pwd; echo \"raw=$RO_URL\"; "
         "echo \"e $RO_URL\" >&2; touch <W>/child.ran; exit 4")
EXEC = ["exec", "--env-var", "RO_URL", "--cwd", "<W>/proj"] + NEON + ["--", "/bin/sh", "-c", CHILD]

CASES = [
    ("query-tsv", {}, [["query", "select id, name from t"] + NEON + ["--role", "app_ro", "--database", "appdb"]]),
    ("query-json-limit", {}, [["query", "select * from t;", "--json", "--limit", "2"] + NEON,
                              ["query", "select * from t", "--limit", "0"] + NEON]),
    ("query-columns-only", {"rows.csv": "a,b\n"}, [["query", "select 1 as a, 2 as b"] + NEON]),
    ("query-empty", {"rows.csv": ""}, [["query", "select 1 where false"] + NEON]),
    ("query-dup-columns", {"rows.csv": "a,a,b\n1,2,3\n\nx\n"}, [["query", "select 1 a, 2 a", "--json"] + NEON]),
    ("refusals", {}, [["query", s] + NEON for s in [
        "", "delete from t", "select 1; select 2", "select * from t for update", "SELECT * FROM t FOR  NO KEY UPDATE",
        "explain analyze select 1", "with x as (select 1) insert into t select * from x", "select 1 -- c",
        "select 1 /* c */", "select '\\x'", "update t set a = 1", "vacuum", "select * into t2 from t",
        "select set_config('a','b',false)", "select pg_sleep(1) for share",
    ]]),
    ("allowed-literals", {}, [["query", s] + NEON for s in [
        "select 'drop table x' as w", "show search_path", "explain select 1", "select 'it''s; fine'",
        "select updated_at from t", "SELECT 1",
    ]]),
    ("psql-fails", {"psql.fail": ""}, [["query", "select 1"] + NEON]),
    ("neon-fails", {"neon.fail": ""}, [["query", "select 1"] + NEON, ["whereis", "--neon-project", "proj-x",
                                                                      "--source", "secrets", "--key", "DB_URL"]]),
    ("neon-missing-args", {}, [["query", "select 1", "--source", "neon", "--branch", "main"]]),
    ("neon-profile", {}, [["query", "select 1", "--neon-profile", "work"] + NEON,
                          ["whereis", "--neon-profile", "work"] + NEON]),
    ("whereis", {}, [["whereis"] + NEON, ["whereis", "--source", "neon", "--branch", "main",
                                         "--neon-project", "proj-x", "--json"]]),
    ("whereis-plain-host", {"url.txt": f"postgres://app%40x:{PW}@db.example.test:6543/\n"},
     [["whereis"] + NEON, ["query", "select 1"] + NEON]),
    ("whereis-unmapped", {"endpoints.json": json.dumps([{"id": "ep-other", "branch_id": "br-9"}])},
     [["whereis"] + NEON]),
    ("whereis-no-branch", {"branches.json": json.dumps({"branches": []})}, [["whereis"] + NEON]),
    ("whereis-bad-json", {"endpoints.json": "not json"}, [["whereis"] + NEON]),
    ("secrets", {"secret.url": URL + "\n"},
     [["query", "select 1", "--source", "secrets", "--key", "DATABASE_URL", "--project-path", "<W>/proj"],
      ["query", "select 1", "--source", "secrets", "--key", "-bad", "--project-path", "<W>/proj"],
      ["whereis", "--source", "secrets", "--project-path", "<W>/proj"]]),
    ("vercel", {"vercel.env": f'OTHER=1\nDATABASE_URL="{URL}"\nEMPTY=\n'},
     [["query", "select 1", "--source", "vercel", "--key", "DATABASE_URL", "--project-path", "<W>/proj"],
      ["whereis", "--source", "vercel", "--key", "DATABASE_URL", "--project-path", "<W>/proj", "--env", "preview",
       "--git-branch", "staging"],
      ["whereis", "--source", "vercel", "--key", "EMPTY", "--project-path", "<W>/proj", "--env", "preview"],
      ["whereis", "--source", "vercel", "--key", "NOPE", "--project-path", "<W>/proj", "--env", "preview",
       "--git-branch", "staging"],
      ["whereis", "--source", "vercel", "--key", "DATABASE_URL", "--project-path", "<W>"]]),
    ("vercel-fails", {"vercel.fail": ""},
     [["whereis", "--source", "vercel", "--key", "DATABASE_URL", "--project-path", "<W>/proj"]]),
    ("bad-urls", {"url.txt": "mysql://u:p@h/db\n"}, [["whereis"] + NEON]),
    ("bad-port", {"url.txt": "postgres://u:p@h:99999/db\n"}, [["whereis"] + NEON]),
    ("no-role", {"url.txt": "postgres://h.example.test/db\n"}, [["whereis"] + NEON]),
    ("exec", {}, [EXEC, EXEC[:-1] + ["exit 0"]]),
    ("exec-options", {"url.txt": URL.replace("sslmode=require", "options=-c%20search_path%3Dx&sslmode=require&a=") + "\n"},
     [EXEC]),
    ("exec-options-ro", {"url.txt": URL + "&options=-c+default_transaction_read_only%3Don\n"}, [EXEC]),
    ("exec-not-ro", {"ro.txt": "off\n"}, [EXEC]),
    ("exec-ro-fails", {"ro.fail": ""}, [EXEC]),
    ("exec-refusals", {}, [
        ["exec", "--env-var", "ro_url", "--cwd", "<W>/proj"] + NEON + ["--", "true"],
        ["exec", "--env-var", "RO_URL"] + NEON + ["--", "true"],
        ["exec", "--env-var", "RO_URL", "--cwd", "<W>/proj"] + NEON,
        ["exec", "--env-var", "RO_URL", "--cwd", "<W>/nope"] + NEON + ["--", "true"],
        ["exec", "--env-var", "RO_URL", "--cwd", "<W>/proj"] + NEON + ["--", "<W>/no-such-binary"],
    ]),
    ("exec-timeout", {}, [["exec", "--env-var", "RO_URL", "--cwd", "<W>/proj", "--timeout", "1"] + NEON +
                          ["--", "/bin/sh", "-c", "sleep 5"]]),
]

CLI = [["-h"], [], ["query"], ["bogus", "--source", "neon"], ["query", "--source", "keychain"],
       ["query", "--source", "neon", "--limit", "x"], ["query", "a", "b", "--source", "neon"],
       ["whereis", "--source", "neon", "--timeout", "1.5"]]


def padded(base):
    w = os.path.join(base, "w" * (W_LEN - len(base) - 1))
    os.makedirs(w)
    return w


def walk(root):
    out = {}
    for d, _, files in os.walk(root):
        for f in files:
            p = os.path.join(d, f)
            with open(p, encoding="utf-8") as fh:
                out[os.path.relpath(p, root)] = fh.read()
    return out


def run(w, argv):
    e = {k: v.replace("<W>", w) for k, v in ENV.items()}
    args = [a.replace("<W>", w) for a in argv]
    p = subprocess.run([sys.executable, "-I", os.path.join(HERE, "runner.py"), SRC, w, "db-ro", *args],
                       capture_output=True, text=True, env=e, cwd=w)
    scrub = lambda s: s.replace(w, "<W>")  # noqa: E731
    return {"args": argv, "stdout": scrub(p.stdout), "stderr": scrub(p.stderr), "code": p.returncode,
            "files": {k: scrub(v) for k, v in walk(w).items() if not k.startswith("bin/")}}


def build(extra):
    w = padded(os.path.realpath(tempfile.mkdtemp()))
    files = dict(BASE, **extra)
    for rel, text in files.items():
        p = os.path.join(w, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w", encoding="utf-8") as f:
            f.write(text.replace("<W>", w))
        if rel.startswith("bin/"):
            os.chmod(p, 0o755)
    return w


def main():
    cases = []
    for name, extra, runs in CASES:
        for _ in range(3):  # a loaded host can stall a stand-in past TIMEOUT_S; rerun the whole case
            w = build(extra)
            start = {k: v.replace(w, "<W>") for k, v in walk(w).items()}
            got = [run(w, a) for a in runs]
            shutil.rmtree(os.path.dirname(w))
            if not any(f"timed out after {60} s" in r["stderr"] for r in got):
                break
        cases.append({"name": name, "files": start, "runs": got})
    w = build({})
    cli = []
    for argv in CLI:
        r = run(w, argv)
        del r["files"]
        cli.append(r)
    shutil.rmtree(os.path.dirname(w))
    source = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)
    json.dump({"source": source, "env": ENV, "w_len": W_LEN, "secret": PW, "cases": cases, "cli": cli},
              sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")


main()
