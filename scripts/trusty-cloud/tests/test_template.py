"""A run that starts from a session template (#14197).

Why: a template goes to a model and to another machine, so what is refused, what is sent and what is recorded must each
be shown, and the operator's own `~/.claude/CLAUDE.md` must never be written.
What: refusals and options through the real CLI in this process; local runs through the real `tc-run` with
`tests/fake_tcode.py`; delivery to a node through the real agent over `tests/fake_evo.py`, which runs the real script.
Every secret here is synthetic and made at run time from parts. `RealTcodeTest` needs a built tcode: see its docstring.
Test: this file.
"""
# #14197: session templates.

import contextlib
import hashlib
import itertools
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import unittest
import warnings
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

from tc_run import cli, gate, nodes, stops, template  # noqa: E402
from tc_run.agent import Agent  # noqa: E402
from tc_run.rundir import RunDir  # noqa: E402
from tests import test_flow  # noqa: E402
from tests.test_signer_state import RealSigner  # noqa: E402
from tests.test_stop_paths import WAIT_S, NodeCase, setUpModule, wait_until  # noqa: E402,F401 - the known_hosts

DEFAULT = HERE.parent / "templates" / "default"
README = (HERE.parent / "README.md").read_text()
MARK = "template-marker-7f3a"
SENTINEL = "the operator's own instructions\n"
SETTINGS = 'model_id = "us.amazon.ergo-2.0"\ndeadline_min = 12\nbudget_usd = 1.5\npm_max_turns = 40\nimage = "node:tpl"\n'
A40 = "aB3" * 13 + "z"
SECRETS = {
    "aws-access-key-id": "AK" + "IA" + "Q7" * 8,
    "aws-access-key-id, an example": "AK" + "IA" + "Q" * 9 + "EXAMPLE",
    "aws-secret-key": "aws_secret_" + "access_key = " + A40,
    "private-key": "-----BEGIN RSA PRIVATE" + " KEY-----\n" + A40,
    "github-token": "gh" + "p_" + "a1" * 18,
    "github-pat": "github" + "_pat_" + "a1" * 11,
    "slack-token": "xo" + "xb-" + "12345678901",
    "anthropic-key": "sk-" + "ant-" + "x1" * 12,
    "sk-key": "sk-" + "proj-" + "x1" * 12,
    "google-key": "AI" + "za" + "b1C-_" * 7,
    "url-sign-in": "registry://user" + ":pass" + "word1" + "@" + "host.invalid/x",
    "secret-assignment, key": "API_" + "KEY=" + "hunter2",
    "secret-assignment, token": "**Token" + ":** hunter2",
    "secret-assignment, secret": '"client_' + 'secret": "hunter2"',
    "secret-assignment, password": "pass" + "word: hunter2",
}
HUNTER = "hunter2"
LONG = "a1B2" * 12
SECRETS |= {            # the gaps of the first list (review of #14197)
    "secret-assignment, next line": "api_" + "key:\n  " + HUNTER,
    "secret-assignment, no-break space": "pass" + "word:\u00a0" + HUNTER,
    "secret-assignment, wide space": "pass" + "word\u3000=\u2003" + HUNTER,
    "secret-assignment, many blanks": "api_" + "key" + " " * 40 + "=" + " " * 40 + HUNTER,
    "secret-assignment, fullwidth colon": "pass" + "word\uff1a" + HUNTER,
    "secret-assignment, fullwidth word": "\uff50\uff41ss" + "word: " + HUNTER,
    "secret-assignment, tokens": "tok" + "ens: " + HUNTER,
    "secret-assignment, secrets": "sec" + "rets = " + HUNTER,
    "secret-assignment, pwd": "PW" + "D=" + HUNTER,
    "secret-assignment, a variable pwd": "$pw" + "d = " + HUNTER,
    "secret-assignment, passphrase": "pass" + "phrase: " + HUNTER,
    "secret-assignment, credential": "cred" + "ential: " + HUNTER,
    "secret-assignment, credentials": "cred" + "entials: " + HUNTER,
    "authorization, bearer": "Author" + "ization: Bearer " + HUNTER,
    "authorization, basic": "-H 'author" + "ization:  basic " + HUNTER + "'",
    "url-signature, sig": "https://host.invalid/x?se=1&s" + "ig=" + HUNTER,
    "url-signature, Signature": "https://host.invalid/x?Sig" + "nature=" + HUNTER,
    "url-signature, vendor": "https://host.invalid/x?a=1&X-Amz-Sig" + "nature=" + HUNTER,
    "secret-option, password": "tool --pass" + "word " + HUNTER,
    "secret-option, long": "tool --api-" + "key '" + HUNTER + "'",
    "secret-option, curl": "curl -u " + "someone:" + HUNTER + " https://host.invalid",
    "secret-option, curl with more": "curl -sS" + "u 'someone:" + HUNTER + "'",
    "secret-option, curl in backticks": "run `-" + "u someone:" + HUNTER + "`",
    "secret-option, user": "curl --us" + "er=someone:" + HUNTER,
    "secret-name-and-value, yaml": "- name: DB_PASS" + "WORD\n  value: " + HUNTER,
    "secret-name-and-value, reversed": "- value: " + HUNTER + "\n  name: DB_PASS" + "WORD",
    "secret-name-and-value, json": '{"name": "API_' + 'KEY", "value": "' + HUNTER + '"}',
    "gitlab-token": "gl" + "pat-" + LONG[:20],
    "package-token, npm": "npm" + "_" + LONG[:36],
    "package-token, pypi": "pypi" + "-AgEIcHlwaS5vcmc" + LONG,
    "package-token, hugging face": "h" + "f_" + LONG[:34],
    "service-key, stripe": "sk" + "_live_" + LONG[:24],
    "service-key, stripe restricted": "rk" + "_live_" + LONG[:24],
    "service-key, sendgrid": "S" + "G." + LONG[:22] + "." + LONG[:43],
    "service-key, telegram": "123456789" + ":AA" + LONG[:33],
    "slack-token, app": "xa" + "pp-1-" + LONG,
    "slack-webhook": "https://hooks.sl" + "ack.com/services/" + "T0/B0/" + LONG,
    "google-key, access": "ya" + "29." + LONG,
    "google-key, client secret": "GOC" + "SPX-" + LONG[:28],
    "bedrock-key": "AB" + "SK" + LONG,
    "private-key, age": "AGE-SEC" + "RET-KEY-1" + "Q7" * 29,
    "json-web-token": "ey" + "JhbGciOiJIUzI1NiJ9" + ".ey" + "JzdWIiOiIxMjM0NTY3ODkwIn0." + LONG,
    "url-sign-in, no colon": "https://" + LONG + "@" + "host.invalid/x",
    "url-sign-in, long": "https://o:" + "a" * 600 + "@" + "host.invalid/x",
    "url-sign-in, after git": "ssh://git@" + HUNTER + "@" + "host.invalid/x",
    "url-sign-in, no scheme": "git@" + HUNTER + "@" + "host.invalid:x",
}
LABELS = ("key", "tok" + "en", "sec" + "ret", "pass" + "word", "pass" + "wd", "pw" + "d", "pass" + "phrase", "cred" + "ential")
AT, SLACK = "@", "https://hooks.sl" + "ack.com/"
URL = "https:" + "//"
# Each form that the README names as refused: the words it uses, and spellings of it.
FORMS = {
    "AWS": ("AK" + "IA" + "Q7" * 8, "AS" + "IA" + "Z3" * 8, "aws_secret_" + "access_key " + A40),
    "Bedrock": ("AB" + "SK" + LONG, "bedrock-" + "api-key-" + LONG),
    "Anthropic": ("sk-" + "ant-api03-" + LONG, "sk-" + "ant-admin01-" + LONG),
    "`sk-`": ("sk-" + LONG, "sk-" + "proj-" + LONG, "x=sk-" + "svcacct-" + LONG),
    "GitHub": (*(f"gh{kind}_" + LONG[:36] for kind in "pousr"), "github" + "_pat_" + LONG),
    "GitLab": (*(f"gl{kind}-" + LONG[:20] for kind in ("pat", "dt", "rt", "ptt", "oas")), "GR13" + "48941" + LONG[:20]),
    "Slack (also a webhook URL)": ("xo" + "xp-" + LONG, "xo" + "xe.xo" + "xb-1-" + LONG, "xa" + "pp-1-" + LONG, SLACK + "services/T0/B0/" + LONG,
                                   SLACK + "workflows/T0/A0/" + LONG),
    "Google (API key, access token, client secret)": ("AI" + "za" + LONG[:35], "ya" + "29.a0" + LONG, "ya" + "29." + LONG, "GOC" + "SPX-" + LONG[:28]),
    "npm": ("npm" + "_" + LONG[:36], "//registry.invalid/:_auth" + "Token=" + LONG),
    "PyPI": ("pypi" + "-AgEIcHlwaS5vcmc" + LONG, "pypi" + "-AgENdGVzdC5weXBp" + LONG),
    "Hugging Face": ("h" + "f_" + LONG[:34], "(h" + "f_" + LONG[:37] + ")"),
    "Stripe live": ("sk" + "_live_" + LONG[:24], "rk" + "_live_" + LONG[:24]),
    "SendGrid": ("S" + "G." + LONG[:22] + "." + LONG[:43], "S" + "G." + "a-_" * 7 + "b." + LONG[:43]),
    "Telegram": ("123456789" + ":AA" + LONG[:33], "1234567890" + ":AA" + LONG[:33], "654321" + ":" + LONG[:35]),
    "JSON Web Token": ("ey" + "JhbGciOiJIUzI1NiJ9" + ".ey" + "JzdWIiOiIxMjM0In0." + LONG, "ey" + "J4NXQiOiJhYmMifQ" + ".ey" + "JzdWIiOiIxMjM0In0." + LONG,
                       "ey" + "JlbmMiOiJBMjU2R0NNIn0" + "." + LONG + "." + LONG),
    "private key": ("-----BEGIN PRIVATE" + " KEY-----", "-----BEGIN OPENSSH PRIVATE" + " KEY-----", "-----BEGIN PGP PRIVATE" + " KEY BLOCK-----"),
    "age key": ("AGE-SEC" + "RET-KEY-1" + "Q7" * 29, "age-sec" + "ret-key-1" + "q7" * 29, "AGE-SEC" + "RET-KEY-PQ-1" + "Q7" * 40),
    "`:` or `=`": (*(f"{label}: {HUNTER}" for label in LABELS), *(f"{label.upper()}S={HUNTER}" for label in LABELS), *(f"db{label}s = {HUNTER}" for label in LABELS),
                   *(f"my_{label.title()} := '{HUNTER}'" for label in LABELS)),
    "also in bold or italics": ("Pass" + f"word: **{HUNTER}**", "- **Pass" + f"word**: **{HUNTER}**", "API_" + f"KEY = *{HUNTER}*",
                               "pass" + f"word:\n* {HUNTER}", "**Tok" + f"en:** **{HUNTER}**",
                               *(f"_{label}_: _{HUNTER}_" for label in LABELS), *(f"- __{label.title()}s__ = __{HUNTER}__" for label in LABELS),
                               "**_API_" + f"KEY_**: {HUNTER}", "_Author" + f"ization_: _Bearer {HUNTER}_", "__Author" + f"ization:__ __Basic {HUNTER}__"),
    "also with a backslash before it": ('curl -d "{\\"pass' + f'word\\": \\"{HUNTER}\\"}}"', "{\\'api_" + f"key\\': \\'{HUNTER}\\'}}",
                                       '"{\\"Author' + f'ization\\": \\"Bearer {HUNTER}\\"}}"'),
    "a bracket or a quote": (f"config['pass" + f"word'] = '{HUNTER}'", f'env["API_TOK' + f'EN"]: {HUNTER}', f"`pass" + f"word`: {HUNTER}"),
    "the next one that is not empty": (*(f"{label}:\n\n\n  {HUNTER}" for label in LABELS), *(f"{label}s =\n{HUNTER}" for label in LABELS)),
    "whose name holds a label": (
        *(f"tool --{label} {HUNTER}" for label in LABELS), *(f"tool --{label}s '{HUNTER}'" for label in LABELS), *(f"--{label}={HUNTER}" for label in LABELS),
        *(f"--{label}s={HUNTER}" for label in LABELS), *(f"x --db{label}   {HUNTER}" for label in LABELS), *(f"x --my-{label}-2 {HUNTER}" for label in LABELS),
        *(f"--db{label}={HUNTER}" for label in LABELS), *(f"--my-{label}-2={HUNTER}" for label in LABELS), "--access" + f"Token {HUNTER}", "--api" + f"key {HUNTER}",
        "--access" + f"Token={HUNTER}", "-pass" + f"word {HUNTER}", "--pass" + f"word \\\n  {HUNTER}", "`--api_" + f"key {HUNTER}`"),
    "letters, digits, `-`, `_` and `.`": (
        "--auth.tok" + f"en {HUNTER}", "--db.pass" + f"word '{HUNTER}'", "--auth.tok" + f"en-x={HUNTER}", "-db.pass" + f"word.main {HUNTER}",
        "--auth.tok" + f"en=-{HUNTER}"),
    "directly after `=`": ("--dbTok" + f"enValue=-{HUNTER}", "--pass" + f"word=--{HUNTER}", "-tok" + f"en=-{HUNTER}"),
    "`--max-tokens 100`": ("--max-tok" + "ens 100", "--max-tok" + "ens=100"),
    "in the `value:` next to a `name:`": (
        "- name: DB_PASS" + f"WORD\n  value: {HUNTER}", "- name: 'API_" + f"KEY_2'\n\n  value: '{HUNTER}'", '{"name": "API_' + f'KEY", "value": "{HUNTER}"}}',
        '{"name": "API_' + f'KEY", "type": "x", "value": "{HUNTER}"}}', '{"value": "' + HUNTER + '", "name": "API_' + 'KEY"}',
        f"- value: {HUNTER}\n  name: DB_PASS" + "WORD", f"- value: {HUNTER}\n\n  name: DB_PASS" + "WORD", '{"value": "' + HUNTER + '",\n "name": "API_' + 'KEY"}'),
    "text before `@` in the host part of a URL": (
        URL + "user:" + HUNTER + AT + "host.invalid", URL + HUNTER + AT + "host.invalid/x", "ssh://git:" + HUNTER + AT + "host.invalid",
        "ssh://git" + AT + HUNTER + AT + "host.invalid", "postgres://a:b" + AT + "host.invalid", "https:\\/\\/a:" + HUNTER + AT + "host.invalid"),
    "`Authorization: Bearer` or `Basic`": ("Author" + f"ization: Bearer {HUNTER}", "author" + f"ization: basic {HUNTER}", '"Author' + f'ization": "Bearer {HUNTER}"',
                                          "h['Author" + f"ization'] = 'Basic {HUNTER}'", "set('Author" + f"ization', 'Bearer {HUNTER}')"),
    "`sig=` or `signature=`": (URL + "h.invalid/x?s" + "ig=" + HUNTER, URL + "h.invalid/x?a=1&S" + "IG=" + HUNTER, URL + "h.invalid/x?a=1&sig" + "nature=" + HUNTER,
                               URL + "h.invalid/x?Sig" + "nature=" + HUNTER, URL + "h.invalid/x?a=1&X-Goog-Sig" + "nature=" + HUNTER),
    "after `-u` or `--user`": tuple(f"curl {option}{pair}" for option in ("-u ", "-u", "-sSu ", "--user ", "--user=", "--proxy-user ") for pair in (
        f"me:{HUNTER}", f"'me:{HUNTER}'", f'"$USER":{HUNTER}', f"'me':'{HUNTER}'", f"me:'{HUNTER}'", f'"me too:{HUNTER}"')),
    "`/Users/<name>`": ("/Users/" + "somebody", "/users/" + "somebody/x", "/USERS//" + "somebody", "file:///Users/" + "somebody"),
    "`/home/<name>` other than `/home/agent`": ("/home/" + "somebody", "/HOME//" + "somebody/x", "/home/" + "agents", "/home/" + "Agent/x"),
    "a path from `/home/agent` with `..`": ("/home/agent/..", "/home/agent/../x", "`/home/agent/a/../../x`", "/home//agent//../x"),
    "`/root/`": ("/ro" + "ot/x", "'/RO" + "OT/x'", "file:///ro" + "ot/x"),
    "`/var/root`": ("/var/ro" + "ot", "/private/var/ro" + "ot/x", "/var//ro" + "ot/x"),
    "`~/`": ("see ~" + "/x", "'~" + "/x'", "~" + "somebody/x"),
    "`$HOME/`": ("$HO" + "ME/x", "${HO" + "ME}/x", '"$HO' + 'ME"/x'),
    "`%USERPROFILE%`": ("%USER" + "PROFILE%\\x", "%user" + "profile%"),
    "`C:\\Users\\`": ("C:" + "\\Users\\" + "somebody", "c:" + "/users/" + "somebody", "C:" + "\\\\Users\\\\" + "somebody", "D:" + "\\Users\\" + "x"),
    "a control character": ("a\0b", "a\x1bb", "a\x0bb", "a\x85b"),
    "a carriage return without a line feed": ("a\rb", "a\r\r\nb"),
    "zero-width": ("a\u200bb", "a\u200db", "a\ufeffb"), "bidirectional": ("a\u202eb", "a\u2066b", "a\u200fb"),
    "other format characters": ("a\u00adb", "a\u2060b", "a\U000e0041b"), "the Unicode line and paragraph separators": ("a\u2028b", "a\u2029b"),
    "An emoji joined from several": ("\U0001f468\u200d\U0001f4bb", "\U0001f3f3\ufe0f\u200d\U0001f308"),
}
PATHS = {"users": "/Users/" + "somebody/notes", "home": "/home/" + "somebody/notes", "agent2": "/home/" + "agent2/x",
         "tilde": "see ~" + "/notes", "windows": "C:" + "\\Users\\" + "somebody", "windows, slash": "c:" + "/Users/" + "somebody",
         "$HOME": "$HO" + "ME/notes", "${HOME}": "${HO" + "ME}/notes", "quoted $HOME": '"$HO' + 'ME"/notes', "profile": "%USER" + "PROFILE%\\notes",
         "root": "/ro" + "ot/notes", "var root": "/var/ro" + "ot", "users, lower": "/users/" + "somebody", "users, upper": "/USERS/" + "somebody",
         "users, two": "/Users//" + "somebody", "home, two": "/home//" + "somebody", "agent, up": "/home/agent/../" + "somebody",
         "agent, up later": "see `/home/agent/a/b/../../../" + "somebody`", "agent, two up": "/home//agent//../" + "somebody"}
HIDDEN = {"zero width space": "\u200b", "zero width joiner": "\u200d", "word joiner": "\u2060", "byte order mark": "\ufeff", "soft hyphen": "\u00ad",
          "bidi override": "\u202e", "bidi isolate": "\u2066", "arabic mark": "\u061c", "tag": "\U000e0041", "line separator": "\u2028",
          "paragraph separator": "\u2029", "lone return": "\r", "grapheme joiner": "\u034f", "hangul filler": "\u3164"}
ORDINARY = """# Instructions for this repository

Work in `/work`. The home is `/home/agent`; tools are in /home/agent/bin. See ../docs and /etc/hosts.
Clone over ssh://git""" "@" """example.invalid/team/repo.git, or git""" "@" """example.invalid:team/repo.git.

## Rules

1. Keep each change small. One commit has one purpose; its subject says why.
2. Use at most 100 tokens for a summary, and be brief.
3. Read the key point first. A keyword is no secret, a password never goes into a file.
4. Take the risk-averse-and-well-known-way. About ~5/10 of the files need no change.
5. Names are in `snake_case`; constants in UPPER_CASE. \u26a0\ufe0f Do not rename a public one.

| Command | What it does |
|---|---|
| `make test` | all tests; `make test T=tests/test_a.py` runs one file |
| `-u 1000:1000` | the user and group of a container |
| `docker run -u 1000:1000 -v "$PWD":/work img` | the container |
| `sort -u names.txt` | each name once |
| `git log --author=me --since=2.weeks` | recent work |

## Style

- Dates: 2026-12-28T07:00:00Z. Ratios: 3:1. Ports: 8080:80. Versions: 1.2.3-rc.1.
- "Quotes" and \u201ccurly quotes\u201d are both fine; so are \u2013 and \u2014, \u00e9, \u4f60\u597d and \U0001f600.
- Links: https://example.invalid/a@b, https://example.invalid/q?design=1&page=2#part, http://localhost:8080/.
- YAML:

```yaml
jobs:
  - name: build
    value: 3
    runs-on: ubuntu-latest
```

```python
def area(width: int, height: int) -> int:
    return width * height
```

Email the team at team""" "@" """example.invalid when a check fails twice.
""" + "".join(f"- Step {n}: check part {n} of the change, then say what you could not check.\n" for n in range(1, 61))



def write_template(folder, settings="", instructions=None, **extra):
    folder.mkdir(parents=True)
    (folder / "template.toml").write_text(settings)
    if instructions is not None:
        (folder / "CLAUDE.md").write_text(instructions)
    for name, text in extra.items():
        (folder / name).write_text(text)
    return folder


def sha(data):
    return hashlib.sha256(data).hexdigest()


def fake_home(case):
    """An operator's home with instructions of its own; the test fails when anything in it changes."""
    home = Path(tempfile.mkdtemp(prefix="tch", dir="/tmp"))
    case.addCleanup(shutil.rmtree, home, True)
    (home / ".claude").mkdir()
    (home / ".claude" / "CLAUDE.md").write_text(SENTINEL)
    before = {p.relative_to(home): p.stat().st_mtime_ns for p in home.rglob("*")}

    def unchanged():
        case.assertEqual({p.relative_to(home): p.stat().st_mtime_ns for p in home.rglob("*")}, before)
        case.assertEqual((home / ".claude" / "CLAUDE.md").read_text(), SENTINEL)

    return home, unchanged


class TemplateCase(RealSigner, NodeCase):
    """The real CLI over the fake node, with an operator's home that must not change.

    Where no run starts, the signer is only a line in its log, and `start` records a process that is gone (#14626).
    """

    REAL = False                        # whether each run has a real signer, which it must end

    def setUp(self):
        super().setUp()
        olds = itertools.count(1000)
        if not self.REAL:
            known = mock.patch.object(cli, "identify", lambda state: {"pid": os.getpid(), "started": f"{next(olds)}-01-01T00:00:00Z", "why": None})
            known.start()
            self.addCleanup(known.stop)
        self.home, self.home_unchanged = fake_home(self)
        env = mock.patch.dict(os.environ, {"HOME": str(self.home)})
        env.start()
        self.addCleanup(env.stop)
        os.environ.pop("TC_IMAGE", None)
        self.folder = self.tmp / "operator-only" / "mine"
        self.budget("3.00")

    def budget(self, usd):
        (self.tmp / "signer.jsonl").write_text(self.start_line(usd))

    @staticmethod
    def start_line(usd, pid=None):
        """The `start` line of a signer whose process lives (this one's when no pid is given)."""
        line = {"event": "start", "upstream_fake": True, "pid": pid or os.getpid(), "time": "2026-12-28T00:00:00.000+00:00",
                **({} if usd is None else {"budget_usd": usd})}
        return json.dumps(line) + "\n"

    def signer(self, usd="3.00", before=""):
        """A real signer, its log after the lines `before`."""
        self.log = self.tmp / "signer.jsonl"
        self.log.unlink(missing_ok=True)
        self.log.write_text(before)
        self.first = self.start_signer(self.log, "--budget", usd)

    def assert_signer_ended(self, by):
        """#14626: the checked signer is gone, `run.json` proves it, and `status` prints it."""
        self.assertIsNotNone(self.first.poll(), "tc-run has finished, and its signer still lives")
        state = self.rd.load()
        end = state["signer_end"]
        self.assertEqual((end["result"], end["by"], end["pid"], state["signer_process"]["pid"], state["signer_checked"]["pid"]),
                         ("ended", by, *[self.first.pid] * 3), end)
        code, out, err = self.verb("status", self.rd.path.name)
        self.assertEqual((code, "signer=ended\n" in out, "fully_decommissioned" in out), (0, True, False), out + err)
        self.assertIn(f"signer_end=ended by {by} (", out)

    def template(self, settings="", instructions=None, **extra):
        shutil.rmtree(self.folder, True)
        shutil.rmtree(self.runs, True)          # of a case before, so that each is judged alone
        return write_template(self.folder, settings, instructions, **extra)

    def state(self, *extra, node="local"):
        """The run record that `start` makes."""
        args = ["start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD", "--task", "t", "--test", "true",
                *extra] if node == "local" else self.start_args(*extra)
        _, self.rd, state = cli.register(cli._parser().parse_args(args))
        return state

    def assert_refused(self, *hidden, why="", args=None):
        """Exit 1, no run directory, no process and nothing hidden in the output, which is returned."""
        with mock.patch.object(cli.subprocess, "Popen", side_effect=AssertionError("an agent was started")), \
                mock.patch.object(gate, "start", side_effect=AssertionError("a node command was started")), \
                warnings.catch_warnings():
            warnings.simplefilter("ignore", ResourceWarning)    # of a file an earlier test left, collected at this moment
            code, out, err = self.verb(*(args or self.start_args("--template", str(self.folder))))
        self.assertEqual((code, out), (1, ""), err)
        self.assertEqual(len(err.splitlines()), 1, err)
        self.assertRegex(err, why)
        for text in (*hidden, str(self.tmp), "operator-only"):
            self.assertNotIn(text, err)
        self.assertEqual(list(self.runs.glob("*")), [])
        self.assertFalse((self.evo / "steps").exists())
        self.home_unchanged()
        return err


class RefusalTest(TemplateCase):
    def test_a_secret_in_either_file_is_refused_by_name_only(self):
        for case, secret in SECRETS.items():
            for name in ("template.toml", "CLAUDE.md"):
                with self.subTest(case=case, file=name):
                    commented = "".join(f"# {line}\n" for line in secret.splitlines())
                    self.template(**({"settings": commented} if name == "template.toml" else
                                     {"instructions": f"Work well.\n\n{secret}\n"}))
                    shown = [part for part in re.split(r"[\s\"]", secret) if len(part) > 5]
                    self.assert_refused(*shown, HUNTER, why=f"{name}: rule {case.split(',')[0]} in line ")

    def test_every_rule_of_the_image_scan_is_a_rule_here(self):
        scan = (HERE.parent / "container" / "scan_image.py").read_text()
        names = set(re.findall(r'^    \("([a-z-]+)", re\.compile', scan, re.M))
        self.assertEqual(len(names), 7)
        self.assertLessEqual(names, {name for name, _ in template.RULES})

    def test_a_private_path_in_either_file_is_refused(self):
        for case, path in {**PATHS, "this home": str(self.home), "this home, inside": f"{self.home}/notes"}.items():
            for name in ("template.toml", "CLAUDE.md"):
                with self.subTest(case=case, file=name):
                    self.template(**({"settings": f"# {path}\n"} if name == "template.toml" else {"instructions": path}))
                    self.assert_refused(path, "somebody", why=f"{name}: rule private-path in line 1")

    def test_every_form_that_the_readme_names_is_refused_in_either_file(self):
        section = " ".join(README.split("## Session templates\n")[1].split("\n## ")[0].split())
        for form, spellings in FORMS.items():
            with self.subTest(form=form):
                self.assertIn(form, section)
            self.assertGreater(len(spellings), 1)
            for spelling in spellings:
                for name in ("template.toml", "CLAUDE.md"):
                    with self.subTest(form=form, spelling=ascii(spelling), file=name):
                        text = "\n".join(f"# {line}" for line in spelling.split("\n")) if name == "template.toml" else spelling
                        folder = self.template(instructions="x\n")
                        (folder / name).write_bytes(f"{text}\n".encode())
                        with self.assertRaisesRegex(template.TemplateError, f"{name}: (rule|a control|a hidden)") as refused:
                            template.load(str(folder))
                        self.assertNotIn(HUNTER, str(refused.exception))

    def test_the_forms_that_the_readme_allows_and_options_without_a_value_pass(self):
        for text in ("ssh://git" + AT + "host.invalid/x", URL + "git" + AT + "host.invalid/x", "docker run -u 1000:1000 x", '-v "$PWD":/work', "pass" + "word: ****",
                     "\u26a0\ufe0f", "/home/agent/x", "Use `--pass" + "word`, or --tok" + "en, or --api-key.", "tool --show-keys --all", "tool --keys", "(--tokens)",
                     "--pass" + "word -", "A well-known-key point.", "- name: build\n  value: 3", '-v \\"$PWD\\":/work', "Use --max-tok" + "ens. Then go on.",
                     "See --auth.tok" + "en. Then go on.", "--auth.tok" + "en --all", "--config.file x", "my_tok" + "en_count: 5, key_id = 7",
                     "The _key_ point: be brief. Name it __tok" + "en_limit__: a number.", "sort -u names.txt", "-user x"):
            with self.subTest(text=ascii(text)):
                self.assertIsNone(template.problem(text))

    def test_a_character_that_is_not_shown_is_refused_in_either_file(self):
        for case, char in HIDDEN.items():
            for name in ("template.toml", "CLAUDE.md"):
                with self.subTest(case=case, file=name):
                    text = f"# one\n# pass{char}word\n"
                    folder = self.template(instructions="x\n")
                    (folder / name).write_bytes(text.encode())
                    self.assert_refused(char, why=f"{name}: a (control|hidden) character in line 2")

    def test_ordinary_instructions_of_a_hundred_lines_pass(self):
        self.assertGreater(len(ORDINARY.splitlines()), 90)
        for text in (ORDINARY, ORDINARY.replace("\n", "\r\n"), (DEFAULT / "CLAUDE.md").read_text()):
            folder = self.template((DEFAULT / "template.toml").read_text(), "")
            (folder / "CLAUDE.md").write_bytes(text.encode())
            self.assertEqual(self.state("--template", str(folder))["template"]["files"]["CLAUDE.md"], sha(text.encode()))

    def test_ordinary_text_and_the_nodes_own_home_are_no_hit(self):
        self.template(instructions="Work in /work. The home is /home/agent, its files are in /home/agent/x.\nUse at most 100 tokens, "
                      "be brief.\nThe key point\nis: see https://example.invalid/a@b and git clone ssh://git" "@example.invalid/r.\n"
                      "Take the risk-averse-and-well-known-way. About ~5/10.\n")
        self.assertEqual(self.state("--template", str(self.folder))["template"]["name"], "mine")

    def test_a_link_or_another_kind_of_file_is_refused(self):
        secret = self.tmp / "credentials"
        secret.write_text(f"{MARK}\n")
        for name in ("template.toml", "CLAUDE.md"):
            for kind in ("link", "pipe", "folder"):
                with self.subTest(file=name, kind=kind):
                    path = self.template(instructions="x\n") / name
                    path.unlink()
                    {"link": lambda: path.symlink_to(secret), "pipe": lambda: os.mkfifo(path), "folder": path.mkdir}[kind]()
                    self.assert_refused(MARK, "credentials", why=f"{name} is ")

    def test_any_other_entry_is_refused_and_a_name_that_may_be_a_secret_is_not_shown(self):
        for extra in (".env", "CLAUDE.local.md", "settings.json", ".mcp.json", "claude.md.bak"):
            with self.subTest(extra=extra):
                self.template(**{extra: MARK})
                self.assert_refused(MARK, why=f"it holds {re.escape(extra)}; only")
        for extra in (SECRETS["github-token"], "two\nlines", "\x1b[2J", "x" * 60):
            with self.subTest(extra=extra):
                self.template(**{extra: MARK})
                self.assert_refused(MARK, extra, why="an entry whose name is not shown")
        (self.template() / "agents").mkdir()
        self.assert_refused(why="it holds agents; .*not supported yet")

    def test_the_operators_own_claude_folder_is_refused(self):
        self.folder = self.home / ".claude"
        self.assert_refused(SENTINEL.strip(), str(self.home), why="it holds|template.toml is missing")
        other = self.home / "shaped"
        shutil.copytree(self.folder, other)
        (other / "template.toml").touch()
        (other / "settings.json").write_text("{}")
        self.home_unchanged = lambda: None
        self.folder = other
        self.assert_refused(SENTINEL.strip(), str(self.home), why="it holds settings.json")

    def test_a_folder_that_is_missing_or_no_folder_is_refused_without_its_path(self):
        self.assert_refused(why=r"the folder cannot be read \(No such file")
        self.folder.parent.mkdir()
        self.folder.write_text("x")
        self.assert_refused(why=r"the folder cannot be read \(Not a directory")
        self.assert_refused(why="the folder cannot be read", args=self.start_args("--template", ""))

    def test_settings_that_are_not_plain_known_options_are_refused_without_their_text(self):
        for settings, why in (
                (f"{MARK} = 1", "not known; known: budget_usd, deadline_min, image, model_id, pm_max_turns"),
                ("[model_id]\nx = 1", "model_id .* not a plain"), ("version = 1", "not known"), ("image = 3", "image .* not a plain"),
                (f'budget_usd = "{MARK}"', "budget_usd .* not a number"), ("budget_usd = true", "budget_usd .* not a number"),
                ("budget_usd = nan", "budget_usd .* not a number"), ("deadline_min = inf", "deadline_min .* not a number"),
                ("budget_usd = 1" + "0" * 4000, "budget_usd .* not a number"), ("pm_max_turns = 4.0", "pm_max_turns .* not a whole number"),
                (f"image = {MARK}", r"not valid TOML \(line 1\)"), ("a = " + "[" * 4000, "not valid TOML|not known"),
                (f'image = "--{MARK}"', "image .* not a plain"), (f'image = "node:1 --{MARK}"', "image .* not a plain"),
                (f'image = "u:{MARK}@host/x"', "image .* not a plain"), ('image = ""', "image .* not a plain"),
                (f'model_id = "a\\n{MARK}"', "model_id .* not a plain"),
                (f'image = "\\u0041{SECRETS["aws-access-key-id"][1:]}"', "image .*: rule aws-access-key-id$"),
                (f'image = "\\u002f{MARK}"', "image .* not a plain")):
            with self.subTest(settings=settings[:60]):
                self.template(settings)
                self.assert_refused(MARK, SECRETS["aws-access-key-id"][1:], why=why)

    def test_a_file_that_the_patterns_cannot_read_is_refused(self):
        secret = SECRETS["github-token"]
        for name in ("template.toml", "CLAUDE.md"):
            for data, why in ((b"# \xff\xfe", "not UTF-8"), (f"# {secret}".encode("utf-16-le"), "a control character in line 1"),
                              (b"# " + b"x" * 33000, "larger than")):
                with self.subTest(file=name, why=why):
                    (self.template(instructions="x\n") / name).write_bytes(data)
                    self.assert_refused(secret, why=f"{name}.* {why}")

    def test_a_large_file_of_near_misses_is_read_fast(self):
        parts = ("key", "://", "~", "sk-", "git@", "://git@", "-u ", "-u", "-u`", "-u a", "--", "--a-", "--pass", "name: ", "name:", "value:", "value:\n", "name: a", "name: key ", "value: a ", "name: key\n", "-key", "--key ", "-key-", "'", "a:", "-u'", "eyJa", "eyJ.", "-", "- ",
                 "--a.", ".-", "-.", "--key.", "--key=", "--key=-", "key: *", "key:* ", "key\\", "key\\\":", "key_", "_", "authorization_", "authorization:_", "* ", "\\", "authorization\\", "#", "=", ":", "*", "\n", " ", "\u00a0", "/", ".", "a", "eyJ", "/home/", "/home/agent/", "/users/", "authorization:", "?", "&x-a", '"', "$HOME", "0", "\ufdfa", "\u0301")
        heads = ("", "key", "://", "git@", "-u", "--", "--pass", "name:", "value:", "name: a", "authorization:", "/home/agent/", "?", "eyJ", "--key", "--.", "--key.", "--key=", "key:", "key\\", "authorization\\", "key_", "authorization:_", "-u'", "value: a", "name: key ")
        texts = [head + part * (32700 // len(part.encode())) for part in parts for head in heads]
        texts += ["-----BEGIN " + "A" * 32000, "://" + "a" * 32000 + " ", "/home/agent/" + "a/" * 16000 + ".", "key:" + "*" * 16000 + " " * 16000 + "*",
                  "key:" + "* " * 16000]
        slowest = 0.0
        for text in texts:
            text = text.encode()[:32768].decode("utf-8", "ignore")
            began = time.process_time()
            template.problem(text)
            took = time.process_time() - began
            slowest = max(slowest, took)
            self.assertLess(took, 1, ascii(text[:24]))
        if os.environ.get("TC_SHOW_TIMES"):
            print(f"{len(texts)} worst cases of 32 KiB; slowest {slowest:.3f} s", file=sys.stderr)

    def test_a_folder_name_that_breaks_a_rule_is_refused(self):
        for name in (SECRETS["github-token"], "two\nlines"):
            with self.subTest(name=name):
                self.folder = self.tmp / name
                self.template()
                self.assert_refused(name, why="the folder's own name")

    def test_what_a_flag_may_not_be_the_template_may_not_be(self):
        for settings, why in (("deadline_min = 31", "--deadline-min must be"), ("deadline_min = 0", "--deadline-min must be"),
                              ("pm_max_turns = 0", "--pm-max-turns must be"), ("budget_usd = 0", "budget .* above 0"),
                              ("budget_usd = -1", "budget .* above 0")):
            with self.subTest(settings=settings):
                self.template(settings)
                self.assert_refused(why=why)

    def test_a_local_run_that_is_no_mock_run_is_refused(self):
        self.template(instructions=MARK)
        for model in ("live", "fake-upstream"):
            with self.subTest(model=model):
                self.assert_refused(MARK, why="--node local", args=[
                    "start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD", "--task", "t", "--test", "true",
                    "--template", str(self.folder), "--model", model, "--signer-url", "http://127.0.0.1:1",
                    "--signer-log", str(self.tmp / "signer.jsonl")])


class BudgetTest(TemplateCase):
    def test_a_signer_that_allows_more_or_an_unknown_sum_is_refused(self):
        for settings, flags, signer, refused in (
                ("budget_usd = 1.5", (), "3.00", True), ("budget_usd = 1.5", (), "1.51", True),
                ("budget_usd = 1.5", (), "1.50", False), ("budget_usd = 1.5", (), "0.40", False),
                ("budget_usd = 1.5", ("--budget-usd", "3"), "3.00", False), ("budget_usd = 3", ("--budget-usd", "1"), "1.50", True),
                ("", ("--budget-usd", "1"), "1.50", True), ("", (), "3.00", False), ("", ("--budget-usd", "nan"), "3.00", True),
                ("", ("--budget-usd", "inf"), "3.00", True), ("budget_usd = 1.5", (), None, True), ("budget_usd = 1.5", (), "NaN", True),
                ("budget_usd = 1.5", (), "-1", True), ("budget_usd = 1.5", (), "much", True)):
            with self.subTest(settings=settings, flags=flags, signer=signer):
                shutil.rmtree(self.runs, True)
                self.budget(signer)
                self.template(settings)
                args = self.start_args("--template", str(self.folder), *flags)
                if refused:
                    self.assert_refused(why="budget", args=args)
                else:
                    self.assertEqual(self.state(*args[len(self.start_args()):], node="evo")["template"]["name"], "mine")

    def test_without_a_template_the_budget_stays_a_label(self):
        self.assertEqual(self.state("--budget-usd", "1", node="evo")["budget_usd"], 1.0)


class OptionTest(TemplateCase):
    KEYS = ("model_id", "pm_model", "deadline_s", "budget_usd", "pm_max_turns", "image")

    def values(self, *extra):
        shutil.rmtree(self.runs, True)
        state = self.state(*extra)
        return tuple(state[k] for k in self.KEYS), state.get("template", {}).get("sources")

    def test_a_flag_beats_the_template_which_beats_the_environment(self):
        chosen = ("--template", str(self.template(SETTINGS)))
        os.environ["TC_IMAGE"] = "node:env"
        self.assertEqual(self.values(*chosen), (
            ("us.amazon.ergo-2.0", "bedrock/us.amazon.ergo-2.0", 720, 1.5, 40, "node:tpl"),
            dict.fromkeys(("model_id", "deadline_min", "budget_usd", "pm_max_turns", "image"), "template")))
        flags = ("--model-id", "m", "--deadline-min", "30", "--budget-usd", "3", "--pm-max-turns", "1000", "--image", "node:flag")
        self.assertEqual(self.values(*chosen, *flags), (
            ("m", "bedrock/m", 1800, 3.0, 1000, "node:flag"),
            dict.fromkeys(("model_id", "deadline_min", "budget_usd", "pm_max_turns", "image"), "flag")))
        self.template("deadline_min = 5\n")
        self.assertEqual(self.values(*chosen, "--pm-max-turns", "7"), (
            ("us.amazon.ergo-1.0", "bedrock/us.amazon.ergo-1.0", 300, 3.0, 7, "node:env"),
            {"model_id": "default", "deadline_min": "template", "budget_usd": "default", "pm_max_turns": "flag", "image": "env"}))
        del os.environ["TC_IMAGE"]
        self.assertEqual(self.values(*chosen)[1]["image"], "default")

    def test_without_a_template_the_record_is_as_before(self):
        plain = ("us.amazon.ergo-1.0", "bedrock/us.amazon.ergo-1.0", 1800, 3.0, 1000)
        self.assertEqual(self.values(), ((*plain, None), None))
        os.environ["TC_IMAGE"] = "node:env"
        self.assertEqual(self.values(), ((*plain, "node:env"), None))
        self.assertEqual(self.values("--image", "node:flag", "--budget-usd", "9"), (
            (*plain[:3], 9.0, 1000, "node:flag"), None))
        self.assertNotIn("template", self.rd.load())
        self.assertEqual([p.name for p in self.rd.path.iterdir()], ["run.json"])

    def test_the_shipped_template_sets_nothing_and_names_the_drivers_own_values(self):
        self.assertEqual({p.name for p in DEFAULT.iterdir()} - {".DS_Store"}, {"template.toml", "CLAUDE.md"})
        text = (DEFAULT / "template.toml").read_text()
        self.assertEqual(tomllib.loads(text), {})
        shown = tomllib.loads("".join(f"{line[2:]}\n" for line in text.splitlines() if re.match(r"# \w+ = ", line)))
        self.assertTrue(shown.pop("image"))
        self.assertEqual(shown, {"model_id": "us.amazon.ergo-1.0", "deadline_min": 30, "budget_usd": 3.0, "pm_max_turns": 1000})

    def test_the_record_holds_the_checked_bytes_and_no_path(self):
        self.template(SETTINGS, f"{MARK}\n", **{".DS_Store": "finder"})
        state = self.state("--template", str(self.folder) + "/")
        copy = self.rd.path / "template"
        files = {p.name: p.read_bytes() for p in copy.iterdir()}
        self.assertEqual(files, {"template.toml": SETTINGS.encode(), "CLAUDE.md": f"{MARK}\n".encode()})
        self.assertEqual([copy.stat().st_mode & 0o777, *(p.stat().st_mode & 0o777 for p in copy.iterdir())], [0o700, 0o600, 0o600])
        listing = subprocess.run("shasum -a 256 CLAUDE.md template.toml | shasum -a 256", shell=True, cwd=copy,
                                 capture_output=True, text=True, check=True).stdout.split()[0]
        self.assertEqual({k: v for k, v in state["template"].items() if k != "sources"}, {
            "name": "mine", "hash": listing, "files": {name: sha(data) for name, data in files.items()}, "instructions_reach": ["pm"]})
        self.assertEqual(self.rd.load()["template"], state["template"])
        for text in (MARK, str(self.folder), "operator-only"):
            self.assertNotIn(text, self.rd.run_json.read_text())
        shutil.rmtree(self.runs)
        self.template()
        self.assertEqual(self.state("--template", str(self.folder))["template"]["instructions_reach"], [])


class DeliveryTest(TemplateCase):
    """The real agent over the fake node, which runs the delivery script in a home of its own."""

    REAL = True
    TEXT = f"{MARK} \"quoted\" $HOME `id` {{w}} \\n é\n\n"

    def launch(self, instructions=TEXT, settings='image = "node:tpl"\n', usd="3.00", before=""):
        shutil.rmtree(self.runs, True)
        self.signer(usd, before)
        self.new_node(FAKE_TCODE_LOG=self.tmp / "rpc.log")
        (self.tmp / "rpc.log").unlink(missing_ok=True)
        self.template(settings, instructions)
        args = self.start_args("--template", str(self.folder))
        self.assertEqual(args[3:5], ["--image", "img:1"])
        _, self.rd, _ = cli.register(cli._parser().parse_args(args[:3] + args[5:]))
        self.agent = Agent(self.rd)
        self.logged = []
        self.agent.log = self.logged.append
        self.thread = threading.Thread(target=self.agent.main, daemon=True)
        self.addCleanup(self.end_agent, self.agent, self.thread)

    def on_node(self):
        path = self.evo / "home" / ".claude" / "CLAUDE.md"
        return path.read_bytes() if path.exists() else None

    def methods(self):
        path = self.tmp / "rpc.log"
        return [json.loads(line)["method"] for line in path.read_text().splitlines()] if path.exists() else []

    def assert_failed(self, why):
        """A failed start: recorded as such, no task sent, nothing left on the node."""
        self.thread.join(WAIT_S)
        self.assertFalse(self.thread.is_alive())
        state = self.rd.load()
        self.assertEqual((state["stop"]["by"], state["node_status"], state["cleanup"]["result"]), ("boot", "failed", "clean"))
        self.assertRegex(state["node_error"], why)
        self.assertFalse(state.get("boot_done"))
        self.assertEqual(state["tasks"], [])
        self.assertNotIn("task.run", self.methods())
        self.assert_nothing_left()
        self.assert_signer_ended("tc-run agent")
        self.assert_told_nobody()

    def assert_told_nobody(self):
        """The text is in the run's copy and nowhere else on this Mac; the folder's path is nowhere."""
        found = [p.relative_to(self.rd.path) for p in self.rd.path.rglob("*") if p.is_file() and MARK.encode() in p.read_bytes()]
        self.assertEqual(list(map(str, found)), ["template/CLAUDE.md"])
        self.assertFalse([p for p in self.rd.path.rglob("*") if p.is_file() and b"operator-only" in p.read_bytes()])
        for text in ((self.evo / "argv").read_text(), "\n".join(self.logged)):
            self.assertNotIn(MARK, text)
            self.assertNotIn("operator-only", text)
        self.home_unchanged()

    def test_the_node_gets_the_checked_bytes_before_the_first_task_and_no_argv_or_log_has_them(self):
        self.launch()
        (self.evo / "hold").write_text("before .claude/CLAUDE.md")
        self.thread.start()
        self.assertTrue(wait_until((self.evo / "held").exists))
        self.assertNotIn("task.run", self.methods())
        (self.folder / "CLAUDE.md").write_text("edited after the start\n")
        (self.folder / "template.toml").write_text('image = "node:other"\n')
        (self.evo / "go").touch()
        self.assertTrue(wait_until(lambda: self.agent.state.get("boot_done")))
        self.assertEqual(self.on_node(), self.TEXT.encode())
        self.assertEqual((self.evo / "home" / ".claude" / "CLAUDE.md").stat().st_mode & 0o777, 0o600)
        self.assertEqual((self.rd.path / "template" / "CLAUDE.md").read_bytes(), self.TEXT.encode())
        self.assertEqual(self.rd.load()["template"]["files"]["CLAUDE.md"], sha(self.TEXT.encode()))
        self.assertIn("node:tpl", self.rd.node_argv_log.read_text())
        self.assertNotIn("node:other", (self.evo / "argv").read_text())
        self.agent.auto_stop("operator", "the test is over")
        self.thread.join(WAIT_S)
        self.assert_nothing_left()
        self.assert_signer_ended("tc-run agent")
        self.assert_told_nobody()

    def test_a_template_without_instructions_sends_nothing(self):
        self.launch(instructions=None)
        self.thread.start()
        self.assertTrue(wait_until(lambda: self.agent.state.get("boot_done")))
        self.assertIsNone(self.on_node())
        self.assertNotIn(".claude", (self.evo / "argv").read_text())

    def test_a_delivery_that_fails_fails_the_start_and_removes_the_containers(self):
        there = self.evo / "home"
        for how, why in (("fail", "ssh exited 255"), ("lossy", "did not arrive"), ("there", "ssh exited"), ("slow", "was not on the node after")):
            with self.subTest(how=how):
                self.launch()
                if how == "fail":
                    (self.evo / "fail").write_text(".claude/CLAUDE.md")
                elif how == "slow":
                    (self.evo / "slow").write_text("60 .claude/CLAUDE.md")
                    short = mock.patch("tc_run.template.NODE_CMD_TIMEOUT_S", 1.0)
                    short.start()
                    self.addCleanup(short.stop)
                elif how == "there":
                    there = self.evo / "home" / ".claude"
                    there.mkdir(parents=True)
                    (there / "CLAUDE.md").write_text("from the image\n")
                else:
                    (self.evo / how).touch()
                self.thread.start()
                self.assert_failed(why)
                if how == "there":
                    self.assertEqual(self.on_node(), b"from the image\n")

    def test_a_copy_that_was_changed_fails_the_start_and_is_not_sent(self):
        def link(copy):
            (copy / "CLAUDE.md").unlink()
            (copy / "CLAUDE.md").symlink_to(self.home / ".claude" / "CLAUDE.md")

        def swap(copy):
            shutil.rmtree(copy)
            copy.symlink_to(self.folder)

        for how, change, why in (("edited", lambda c: (c / "CLAUDE.md").write_text(f"{MARK} other"), "not what start checked"),
                                 ("settings", lambda c: (c / "template.toml").write_text(""), "not what start checked"),
                                 ("gone", lambda c: (c / "CLAUDE.md").unlink(), "CLAUDE.md is missing"),
                                 ("link", link, "CLAUDE.md is missing, a link"), ("folder", swap, "cannot be read"),
                                 ("grown", lambda c: (c / "CLAUDE.md").write_text("x" * 40000), "larger than")):
            with self.subTest(how=how):
                self.launch()
                change(self.rd.path / "template")
                self.thread.start()
                with mock.patch.object(self, "assert_told_nobody", self.home_unchanged):
                    self.assert_failed(why)
                self.assertIsNone(self.on_node())
                self.assertNotIn(str(self.tmp), self.rd.load()["node_error"])

    def test_a_stop_during_the_delivery_leaves_nothing(self):
        for side in ("before", "after"):
            with self.subTest(side=side):
                self.launch()
                (self.evo / "hold").write_text(f"{side} .claude/CLAUDE.md")
                self.thread.start()
                self.assertTrue(wait_until((self.evo / "held").exists))
                self.agent.auto_stop("operator", "tc-run stop")
                (self.evo / "go").touch()
                self.thread.join(WAIT_S)
                self.assertEqual(self.rd.load()["stop"]["by"], "operator")
                self.assertNotIn("task.run", self.methods())
                self.assert_nothing_left()

    def test_no_node_but_a_mock_runs_own_empty_home_gives_the_local_node_a_home(self):
        real = self.home / "tc-mock-home-x"
        real.mkdir()
        self.home_unchanged = lambda: None
        own = Path(tempfile.mkdtemp(prefix="tc-mock-home-", dir="/tmp"))
        self.addCleanup(shutil.rmtree, own, True)
        link = Path(f"{own}-link")
        link.symlink_to(self.home)
        self.addCleanup(link.unlink)
        for model, home in (("mock", None), ("mock", str(self.home)), ("mock", str(real)), ("mock", str(link)), ("mock", f"{own}-gone"),
                            ("mock", f"{own}/../../{self.home}"), ("live", str(own)), ("fake-upstream", str(own))):
            with self.subTest(model=model, home=home):
                node = nodes.make_node({"node": "local", "run_id": "r1", "model": model, "local_home": home}, RunDir(self.tmp))
                with self.assertRaisesRegex(nodes.NodeError, "only in a mock run"):
                    node.home_env()
        node = nodes.make_node({"node": "local", "run_id": "r1", "model": "mock", "local_home": str(own)}, RunDir(self.tmp))
        self.assertEqual(node.home_env(), {"HOME": str(own)})
        with self.assertRaises(NotImplementedError):
            nodes.Node({"run_id": "r1"}, RunDir(self.tmp)).home_env()


class SignerSwapTest(TemplateCase):
    """The budget is a hard cap: the run ends when the signer that `start` checked is not the one that signs."""

    REAL = True
    launch = DeliveryTest.launch

    def process(self):
        proc = subprocess.Popen(["sleep", "600"])
        self.addCleanup(proc.wait)
        self.addCleanup(proc.kill)
        return proc

    def begin(self, *before):
        """A checked signer that lives, its log and a run that is made, not started."""
        self.launch(settings='image = "node:tpl"\nbudget_usd = 1.5\n', usd="1.50", before="".join(before))

    def swap(self, line, gone=True, replace=False):
        if replace:
            self.log.write_text(line)
        else:
            with self.log.open("a") as log:
                log.write(line)
        if gone:
            self.first.kill()
            self.first.wait()

    def assert_ended(self, gone, new_log=False):
        self.assertTrue(wait_until(lambda: self.agent.state.get("stop")), "the run went on")
        self.thread.join(WAIT_S)
        self.assertFalse(self.thread.is_alive())
        state = self.rd.load()
        self.assertEqual((state["stop"]["by"], state["cleanup"]["result"]), ("signer", "clean"))
        self.assertRegex(state["stop"]["reason"], "^the signer that start checked is not in its log" if new_log else "^another signer started")
        self.assert_nothing_left()
        self.assert_signer_ended("not tc-run" if gone else "tc-run agent")
        self.assertIsNone(self.other.poll(), "tc-run ended a process that `start` did not record")

    def test_another_signer_before_the_agent_starts_ends_the_run(self):
        self.other = self.process()
        other = self.other.pid
        for case, pid, usd, new_log in (("more", other, "3.00", False), ("equal", other, "1.50", False), ("in a new log", other, "1.50", True),
                                        ("in a new log, same pid", None, "3.00", True)):
            with self.subTest(case=case):
                self.begin()
                self.swap(self.start_line(usd, pid or self.first.pid), gone=pid is not None, replace=new_log)
                self.thread.start()
                self.assert_ended(pid is not None, new_log)

    def test_another_signer_during_the_run_ends_it(self):
        self.other = self.process()
        other = self.other.pid
        for case, pid, usd in (("more", other, "3.00"), ("equal", other, "1.50"), ("none", other, None), ("same pid", None, "3.00")):
            with self.subTest(case=case):
                self.begin()
                self.thread.start()
                self.assertTrue(wait_until(lambda: self.agent.state.get("boot_done")))
                self.assertIsNone(self.agent.state.get("stop"))
                self.swap(self.start_line(usd, pid or self.first.pid), gone=pid is not None)
                self.assert_ended(pid is not None)

    def test_an_older_signer_in_the_same_log_does_not_end_the_run(self):
        self.begin(self.start_line("9.00", self.process().pid))
        self.thread.start()
        self.assertTrue(wait_until(lambda: self.agent.state.get("boot_done")))
        time.sleep(1.5)
        self.assertIsNone(self.agent.state.get("stop"))

    def test_without_a_template_another_start_line_changes_nothing(self):
        self.log = self.tmp / "signer.jsonl"
        watch = stops.SignerWatch(str(self.log), lambda r: None, None, expect_fake=True)
        self.log.write_text(self.start_line("1.50"))
        self.assertIsNone(watch.check())
        with self.log.open("a") as log:
            log.write(self.start_line("3.00", self.process().pid) + self.start_line(None))
        self.assertIsNone(watch.check())
        self.signer()
        self.assertNotIn("signer_checked", self.state(node="evo"))

    def test_a_signer_that_tc_run_could_not_end_is_refused_with_a_template_too(self):
        """#14626: one that another run has recorded, and one whose start time cannot be read. No template is kept."""
        self.signer("1.50")
        self.template("budget_usd = 1.5\n", "x\n")
        args = self.start_args("--template", str(self.folder))
        _, first, state = cli.register(cli._parser().parse_args(args))
        code, _, err = self.verb(*args)
        self.assertEqual((code, [p.name for p in self.runs.iterdir()]), (1, [state["run_id"]]), err)
        self.assertRegex(err, rf"\(pid {self.first.pid}\) belongs to run {state['run_id']}")
        shutil.rmtree(first.path)
        with mock.patch.object(nodes, "ps", side_effect=subprocess.TimeoutExpired("ps", 10)):
            code, _, err = self.verb(*args)
        self.assertEqual((code, list(self.runs.iterdir())), (1, []), err)
        self.assertRegex(err, "could never end the signer")
        self.assertFalse((self.evo / "steps").exists(), "the node was asked something")
        self.assertIsNone(self.first.poll(), "a refused start ended the operator's signer")


class ImportTest(unittest.TestCase):
    def test_every_module_can_be_the_first_one_imported(self):
        """`agent` was not, when `template` imported a module that needs `ops`."""
        for path in sorted((HERE.parent / "tc_run").glob("*.py")):
            with self.subTest(module=path.stem):
                proc = subprocess.run([sys.executable, "-I", "-c", f"import sys; sys.path.insert(0, {str(HERE.parent)!r}); import tc_run.{path.stem}"],
                                      capture_output=True, text=True)
                self.assertEqual(proc.returncode, 0, proc.stderr[-300:])

    def test_a_template_may_set_exactly_the_options_without_a_default_in_the_parser(self):
        from tc_run import args, template
        self.assertEqual(template.KEYS, set(args.TEMPLATED))


class LocalCase(unittest.TestCase):
    """A local mock run through the real `tc-run`, in an operator's home that must not change."""

    serve, tc, run_dir, start = (vars(test_flow.FlowTest)[name] for name in ("serve", "tc", "run_dir", "start"))
    wait_for, status, tearDown = (vars(test_flow.FlowTest)[name] for name in ("wait_for", "status", "tearDown"))

    def setUp(self):
        test_flow.FlowTest.setUp(self)
        self.home, self.home_unchanged = fake_home(self)
        self.env["HOME"] = str(self.home)
        self.env.pop("TC_IMAGE", None)

    def state(self):
        return json.loads((self.run_dir() / "run.json").read_text())

    def end(self):
        self.wait_for(lambda: self.status()["run.work_status"] == "done", "the task's end")
        self.tc("finalize", self.run_id)


class LocalRunTest(LocalCase):
    def seen_by_tcode(self):
        """The user layer at each `task.run`."""
        return [r["params"]["text"] for r in map(json.loads, self.rpc_log.read_text().splitlines()) if r["method"] == "user_layer"]

    def run_from(self, folder):
        self.rpc_log.write_text("")
        self.start(None, "--template", str(folder))
        self.end()
        patch = (self.run_dir() / "patch.diff").read_text()
        state = self.state()
        self.assertEqual(re.findall(r"^\+\+\+ b/(.*)$", patch, re.M), ["hello.txt"])
        self.assertEqual(state["test_run"]["exit_code"], 0)
        self.assertEqual(state["checkout_tree"], state["base_tree"])
        self.assertEqual(state["test_run"]["tested_tree"], state["patch"]["tree"])
        self.assertEqual(subprocess.run(["git", "status", "--porcelain"], cwd=self.repo, capture_output=True).stdout, b"")
        self.home_unchanged()
        return state

    def test_a_run_starts_from_the_shipped_template_and_from_an_edited_copy(self):
        state = self.run_from(DEFAULT)
        text = (DEFAULT / "CLAUDE.md").read_text()
        self.assertEqual(self.seen_by_tcode(), [text])
        self.assertEqual((state["template"]["name"], set(state["template"]["sources"].values())), ("default", {"default"}))
        self.tc("follow-up", self.run_id, "more", check=False)
        self.tc("teardown", self.run_id)
        self.assertFalse(Path(state["local_home"]).exists())
        mine = self.tmp / "mine"
        shutil.copytree(DEFAULT, mine)
        (mine / "template.toml").write_text("pm_max_turns = 7\n")
        (mine / "CLAUDE.md").write_text(f"{MARK}\n")
        state = self.run_from(mine)
        self.assertEqual(self.seen_by_tcode(), [f"{MARK}\n"])
        self.assertEqual((state["pm_max_turns"], state["template"]["sources"]["pm_max_turns"]), (7, "template"))
        runs = [r["params"] for r in map(json.loads, self.rpc_log.read_text().splitlines()) if r["method"] == "task.run"]
        self.assertEqual([r["max_turns"] for r in runs], [7])

    def test_a_local_delivery_that_fails_fails_the_start_and_leaves_no_home(self):
        """A home that is gone when the delivery comes is not made again, and the operator's is not used for it."""
        mine = write_template(self.tmp / "mine", "", MARK)
        self.env["TC_RUN_LOCAL_SERVE"] = json.dumps(["/bin/sh", "-c", 'case "$*" in *--version*) ;; *) cd /; case "$HOME" in /tmp/tc-mock-home-*) rm -rf "$HOME";; esac;; esac; exec "$@"', "x",
                                                     *json.loads(self.serve())])
        proc = self.tc("start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD", "--task", "t", "--test", "true",
                       "--template", str(mine), check=False)
        self.run_id = proc.stdout.strip().splitlines()[-1]
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertIn("only in a mock run", proc.stderr)
        self.assertNotIn(MARK, proc.stderr)
        state = self.state()
        self.assertEqual((state["stop"]["by"], state["node_status"], state["tasks"]), ("boot", "failed", []))
        self.assertFalse(Path(state["local_home"]).exists())
        self.home_unchanged()


class ReadmeTest(unittest.TestCase):
    def test_the_copy_commands_make_a_template_once_whatever_the_home_is_called(self):
        section = README.split("## Session templates\n")[1].split("\n## ")[0]
        block = section.split("```\n")[1]
        tmp = Path(tempfile.mkdtemp(prefix="tcq", dir="/tmp"))
        self.addCleanup(shutil.rmtree, tmp, True)
        home = tmp / "a home $(touch hit) ;touch hit"
        home.mkdir()
        for shell in ("bash", "zsh"):
            for _ in range(2):          # a second time must not nest one in the other or replace an edited one
                subprocess.run([shutil.which(shell), "-c", block], cwd=HERE.parents[2], env={"PATH": os.environ["PATH"], "HOME": str(home)},
                               capture_output=True)
                made = home / ".config" / "trusty-cloud" / "templates" / "mine"
                self.assertEqual({p.name for p in made.iterdir()} - {".DS_Store"}, {"template.toml", "CLAUDE.md"})
        self.assertEqual(sorted(p.name for p in tmp.iterdir()), [home.name])
        self.assertFalse((HERE.parents[2] / "hit").exists())

    def test_the_limits_are_in_the_text(self):
        section = " ".join(README.split("## Session templates\n")[1].split("\n## ")[0].split())
        for text in ("reach the PM only", "does not prove that no secret is there", "hard cap", "This list is partial",
                     "other forms pass"):
            self.assertIn(text, section)


@unittest.skipUnless(os.environ.get("TC_REAL_TCODE"), "needs TC_REAL_TCODE: the path of a tcode built from a commit of this checkout")
class RealTcodeTest(LocalCase):
    """What reaches a model, which no fake can show. Needs `TC_REAL_TCODE=<absolute path of a tcode binary>`.

    That tcode must be built from a commit in this checkout's history that has mock mode `echo-edit` (`guard.check_build`
    refuses another), and the host must be able to run its micro coder's sandbox. It uses the scripted mock: no model, no
    credential and no network. tcode runs no task without a content bundle in its home. The node image has one
    (`container/Dockerfile`); here the same script packs this checkout's, and it goes into the mock run's own home.
    A failure keeps the run directory and names it. From `scripts/trusty-cloud`:
    `python3 -I -m unittest discover -s tests -t . -p test_template.py -k RealTcodeTest -v`
    """

    INSTALL = ('case "$HOME" in /tmp/tc-mock-home-*) ;; *) echo "not the home of a mock run" >&2; exit 1;; esac; '
               'mkdir -p "$HOME/.trusty-mpm/content" && cp "$1"/content-* "$HOME/.trusty-mpm/content/" && shift && exec "$@"')  # path-literal: allow (throwaway home of a mock run, not this host's install)

    def bundle(self):
        root, out = HERE.parents[2], self.tmp / "bundle"
        version = tomllib.loads((root / "content" / "manifest.toml").read_text())["bundle"]["version"]
        subprocess.run([str(root / "scripts" / "package_content.sh"), "--version", version, "--out-dir", str(out)], check=True, capture_output=True)
        digest = sha((out / f"content-v{version}.tar.gz").read_bytes())
        (out / "content-lock.toml").write_text(f'tag = "content-v{version}"\nsha256 = "{digest}"\n')
        return out

    @contextlib.contextmanager
    def kept_on_failure(self):
        try:
            yield
        except BaseException as exc:
            kept = tempfile.mkdtemp(prefix="tc-real-tcode-", dir="/tmp")
            shutil.copytree(self.tmp / "runs", kept, dirs_exist_ok=True,
                            ignore=lambda folder, names: [n for n in names if (Path(folder) / n).is_socket()])
            exc.add_note(f"the run directory is kept in {kept}")
            raise

    def test_the_pm_gets_the_instructions_and_the_micro_coder_does_not(self):
        self.env["TC_RUN_LOCAL_SERVE"] = json.dumps(["/bin/sh", "-c", self.INSTALL, "install", str(self.bundle()),
                                                     os.environ["TC_REAL_TCODE"], "serve", "--stdio"])
        mine = write_template(self.tmp / "mine", "", f"Remember {MARK}.\n")
        with self.kept_on_failure():
            proc = self.tc("start", "--node", "local", "--repo", str(self.repo), "--sha", "HEAD", "--task", "edit", "--test", "true",
                           "--mock-mode", "echo-edit", "--template", str(mine))
            self.run_id = proc.stdout.strip().splitlines()[-1]
            self.wait_for(lambda: self.status()["run.work_status"] != "running", "the task's end")
            self.assertEqual(self.status()["run.work_status"], "done", (self.run_dir() / "events.jsonl").read_text())
            self.tc("finalize", self.run_id)
            calls = [json.loads(line) for line in (self.run_dir() / "mock-requests.jsonl").read_text().splitlines()]
            has = {agent: [MARK in json.dumps(c) for c in calls if c["agent"] == agent] for agent in ("pm", "coder")}
            self.assertTrue(has["pm"] and has["coder"], [c["agent"] for c in calls])
            self.assertTrue(all(has["pm"]), has)
            self.assertFalse(any(has["coder"]), has)
            self.home_unchanged()


if __name__ == "__main__":
    unittest.main()
