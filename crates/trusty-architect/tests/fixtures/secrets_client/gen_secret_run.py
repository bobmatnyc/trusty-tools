"""Records the secret-run goldens for tests/secret_run_parity.rs (#12295 W3f-1).

Run: python3 -I gen_secret_run.py <architect checkout> <freeze sha> > secret_run.json
Exports scripts/ at the freeze commit (freeze_source.py) and runs the frozen secret-run.py through runner.py,
whose resolver reads <W>/secrets/<KEY> (no Keychain read, HOLD D78), on synthetic worlds under one temp dir
written as <W>. The children are /bin/sh one-liners. Every value is made up.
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
RAN = ["secret-run.py"]
W_LEN = 72

SECRETS = {"K1": "alpha-secret-value-123", "K2": "short", "URLKEY": "postgres://u:pw@h/db"}
SECRET_SH = "#!/bin/sh\ncat \"<W>/secrets/$2\" 2>/dev/null\nexit 0\n"
BASE = {f"secrets/{k}": v + "\n" for k, v in SECRETS.items()}
BASE["secret.sh"] = SECRET_SH
ENV = {"PATH": "/usr/bin:/bin", "HOME": "<W>", "ARCHITECT_SECRET_CMD": "/bin/sh <W>/secret.sh",
       "CI": "true", "GITHUB_ACTIONS": "true", "KEEP": "kept", "DROP1": "x", "DROP2": "y"}
P = ["--project", "<W>"]


def sh(script):
    return ["--", "/bin/sh", "-c", script]


CASES = [
    ("env-and-scrub", P + ["--env", "DB=K1", "--env", "K2"] + sh(
        'echo "db=$DB k2=$K2"; echo "frag=${DB#alpha-}"; echo "ci=${CI-unset} gh=${GITHUB_ACTIONS-unset} '
        'keep=$KEEP"; echo "err $DB" >&2; echo "u=postgres://bob:hunter2@x/y"; exit 3')),
    ("url-value", P + ["--env", "U=URLKEY"] + sh('echo "$U"; echo "pw@h/db"; echo "u:pw@"')),
    ("unset", P + ["--unset", "DROP1", "DROP2", "--env", "K2", "--unset", "KEEP"] + sh(
        'echo "${DROP1-unset} ${DROP2-unset} ${KEEP-unset} $K2"')),
    ("private", P + ["--env", "K2", "--private-section", "PRIVATE"] + sh(
        'printf "a\\nPRIVATE start\\nhidden $K2\\nmore\\n\\nafter\\nPRIVATE tail\\nx"; printf "PRIVATE e\\n\\ne2\\n" >&2')),
    ("missing-key", P + ["--env", "NOPE"] + sh("echo ran")),
    ("bad-spec", P + ["--env", "1X=K1"] + sh("echo ran")),
    ("bad-spec-empty-key", P + ["--env", "X="] + sh("echo ran")),
    ("no-dashes", P + ["--env", "K1"]),
    ("no-command", P + ["--env", "K1", "--"]),
    ("not-found", P + ["--env", "K1", "--", "<W>/no-such-binary"]),
    ("not-executable", P + ["--", "<W>/secret.sh"]),
    ("no-env", P + sh('echo plain; exit 0')),
    ("timeout", P + ["--env", "K1", "--timeout", "1"] + sh('echo "early $K1"; sleep 30; echo late')),
    ("killed", P + sh('kill -9 $$')),
    ("help", ["-h", "--"]),
    ("bad-option", ["--bogus", "--"]),
    ("missing-project", ["--env", "K1", "--", "true"]),
    ("bad-timeout", P + ["--timeout", "x", "--", "true"]),
    ("unset-empty", P + ["--unset", "--", "true"]),
]


def padded(base):
    w = os.path.join(base, "w" * (W_LEN - len(base) - 1))
    os.makedirs(w)
    return w


def main():
    cases = []
    for name, argv in CASES:
        w = padded(os.path.realpath(tempfile.mkdtemp()))
        for rel, text in BASE.items():
            p = os.path.join(w, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as f:
                f.write(text.replace("<W>", w))
        e = {k: v.replace("<W>", w) for k, v in ENV.items()}
        args = [a.replace("<W>", w) for a in argv]
        p = subprocess.run([sys.executable, "-I", os.path.join(HERE, "runner.py"), SRC, w, "secret-run", *args],
                           capture_output=True, text=True, env=e, cwd=w)
        scrub = lambda s: s.replace(w, "<W>")  # noqa: E731
        cases.append({"name": name, "args": argv, "stdout": scrub(p.stdout), "stderr": scrub(p.stderr),
                      "code": p.returncode})
        shutil.rmtree(os.path.dirname(w))
    source = freeze_source.source(CHECKOUT, FREEZE, RAN, SRC)
    json.dump({"source": source, "env": ENV, "w_len": W_LEN, "secrets": SECRETS, "files": BASE, "cases": cases},
              sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")


main()
