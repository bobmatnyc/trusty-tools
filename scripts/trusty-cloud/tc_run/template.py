"""A session template: a local folder whose settings and instructions one run starts with (#14197).

Why: flags cannot be saved, edited or hashed as one object, and a template that is edited later must not change what a
run appears to have used.
What: `load` reads `template.toml` (required, some of `start`'s own options) and `CLAUDE.md` (optional) once each,
checks those bytes and refuses everything else in the folder. `args.resolve` fills in the options no flag gave. The run keeps
the checked bytes in `<run>/template/`, and `deliver` sends that copy of `CLAUDE.md`, over stdin only, to
`$HOME/.claude/CLAUDE.md` on the node, where tcode's PM reads it. A refusal names the file and the rule, never a text
of the template or the folder's path. The rules are patterns: they cannot prove that no secret is there.
Test: `tests.test_template`.
"""
# #14197: session templates.

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import os
import pwd
import re
import stat
import subprocess
import tomllib
import unicodedata
from typing import Any

from .nodes import NODE_CMD_TIMEOUT_S, Node, NodeError
from .rundir import RunDir, write_atomic
from .signer_cost import _usd

SETTINGS, INSTRUCTIONS = "template.toml", "CLAUDE.md"
LIMITS = {SETTINGS: 4 * 1024, INSTRUCTIONS: 32 * 1024}
IGNORED = ".DS_Store"               # the Finder makes it; never read, never copied
COPY_DIR = "template"               # in the run directory
KEYS = {"model_id", "deadline_min", "budget_usd", "pm_max_turns", "image"}         # `args.TEMPLATED` has the built-in values
# Both reach a command line, so nothing there may read as an option, a second word or a sign-in.
TEXTS = {"model_id": re.compile(r"[A-Za-z0-9][A-Za-z0-9._:/-]{0,255}"),
         "image": re.compile(r"[A-Za-z0-9][A-Za-z0-9._:/-]{0,255}(?:@sha256:[0-9a-f]{64})?")}
WHOLE = {"pm_max_turns"}
# A character nobody sees could split a word of a rule: format characters, separators and the other blanks without a width.
HIDDEN = re.compile("[\u034f\u115f\u1160\u17b4\u17b5\u180b-\u180f\u2028\u2029\u3164\uffa0]")
CONTROL = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]|\r(?!\n)")
VARIATION = re.compile("[\ufe00-\ufe0f\U000e0100-\U000e01ef]")      # they only pick the look of the character before
SHOWN_NAME = re.compile(r"[A-Za-z0-9._-]{1,40}")
# `"$PWD":/work` is the shell's own variable in a mount, not a password.
LABEL = r"(?:key|token|secret|password|passwd|pwd(?!(?<=\$pwd)\\?[\"']?:/)|passphrase|credential)"
# A name and its value in two fields, as in a YAML or JSON list of variables, on one line or on two with only blank ones between.
NAMED = rf"name[\"']?\s*:\s*[\"']?(?=[\w.-]*{LABEL})"
VALUED = r"value[\"']?\s*:\s*\S"
NEXT = r"[^\n]*?(?:\n[\s#,{\[-]*[\"']?)?"
# Those of container/scan_image.py, or stricter, with no exception for examples, and more. Every pattern takes a time that
# grows with the text, not with its square: no unbounded repeat may start again inside what it has already read.
RULES = [
    ("aws-access-key-id", re.compile(r"(?:AKIA|ASIA)[0-9A-Z]{16}")),
    ("aws-secret-key", re.compile(r"(?i)aws_secret_access_key[\"'\s=:]{1,20}[A-Za-z0-9/+]{40}")),
    ("private-key", re.compile(r"-----BEGIN [A-Z0-9 ]{0,40}PRIVATE" r" KEY|(?i:AGE-SECRET" r"-KEY-(?:PQ-)?1)[0-9A-Za-z]{10}")),
    ("github-token", re.compile(r"gh[pousr]_[A-Za-z0-9]{36}")),
    ("github-pat", re.compile(r"github_pat_[A-Za-z0-9_]{22}")),
    ("gitlab-token", re.compile(r"gl(?:pat|oas|dt|rt|rtr|cbt|ptt|ft|imt|agent|soat|ffct)-[0-9A-Za-z_-]{16}|GR1348941[0-9A-Za-z_-]{16}")),
    ("slack-token", re.compile(r"(?:xox[a-z]|xapp)-[0-9A-Za-z-]{10}")),
    ("slack-webhook", re.compile(r"(?i)hooks\.sl" r"ack\.com/[a-z]+/[^\s/]")),
    ("anthropic-key", re.compile(r"sk-ant-[A-Za-z0-9_-]{20}")),
    ("sk-key", re.compile(r"(?<![A-Za-z0-9])sk-[A-Za-z0-9_-]{16}")),
    ("google-key", re.compile(r"AIza[0-9A-Za-z_-]{35}|ya29\.[0-9A-Za-z_-]{10}|GOCSPX-[0-9A-Za-z_-]{10}")),
    ("bedrock-key", re.compile(r"ABSK[A-Za-z0-9+/=]{20}|bedrock-api-key-[A-Za-z0-9+/=]{10}")),
    ("package-token", re.compile(r"npm_[A-Za-z0-9]{30}|pypi-AgE[A-Za-z0-9_-]{10}|hf_[A-Za-z0-9]{30}")),
    ("service-key", re.compile(r"[sr]k_live_[0-9A-Za-z]{10}|SG\.[0-9A-Za-z_-]{22}\.[0-9A-Za-z_-]{10}|[0-9]{6}:[0-9A-Za-z_-]{35}")),
    ("json-web-token", re.compile(r"(?<=[0-9A-Za-z_-]{10})\.eyJ[0-9A-Za-z_-]{10}|eyJ(?:hbGciOi|0eXAiOi|raWQiOi)|(?<![\w-])eyJ[\w-]{10,}+\.[\w-]{10}")),
    # `git@host` alone is no sign-in; one more `@` before the path is.
    ("url-sign-in", re.compile(r":(?:\\?/){2}(?!git@[^\s/@]*(?![^\s/]))[^\s/]*@|git@[^\s/@]+@")),
    ("url-signature", re.compile(r"(?i)[?&;](?:x-[a-z]{1,8}-)?sig(?:nature)?=[^\s&]")),
    ("authorization", re.compile(r"(?i)authorization[\"'`*_\])\\]*\s*[:=,][\"'`*_\s\\]*(?:bearer|basic)\s+\S")),
    ("secret-assignment", re.compile(rf"(?i){LABEL}s?[\"'`*_\])\\]*\s*[:=][=>]?[\s*]*[^\s*]")),
    # `(?>...)`: only the first of a line is tried, else a line of many would take the square of its length.
    ("secret-name-and-value", re.compile(rf"(?im)^(?>[^\n]*?{NAMED}){NEXT}{VALUED}|^(?>[^\n]*?{VALUED}){NEXT}{NAMED}")),
    # A name with dots is a second form: one form for both would start again at each `-` after a dot. A last dot ends a sentence.
    ("secret-option", re.compile(rf"(?i)(?:(?<![\w-])--?(?=[\w-]*{LABEL})[\w-]++|(?<![\w.-])--?(?=[\w.-]*{LABEL})[\w.-]++(?<!\.))"
                                 r"[\s=]++(?:(?<==)|(?!-))\S"
                                 r"|(?<![\w-])(?:-[a-z]{0,8}u|--(?:proxy-)?user)[\s=]*+(?![\"']?[0-9]+:[0-9]+(?![^\s\"'`,)]))"
                                 r"(?:\"[^\"\n:]{0,256}\"?|'[^'\n:]{0,256}'?|[^\s:`]{0,256}):[^\s:]")),
    ("private-path", re.compile(r"(?i)/users/+[^/\s]|/home/+(?!(?-i:agent)(?![\w.-]))[^/\s]|/var/+root(?![\w-])|(?<![\w.})-])/root/"
                                r"|(?<!\S)(?>\S*?/home/+agent/)(?:\S*/)?\.\.(?![\w.-])"
                                r"|~(?:[a-z_][\w.-]{0,63})?/|\$(?:HOME|\{HOME\})[\"']?/|%(?:USERPROFILE|HOMEPATH)%|\$env:(?:USERPROFILE|HOME)"
                                r"|[a-z]:[\\/]{1,4}Users[\\/]")),
]
# `-C`: a file that is there already is never replaced. The read-back proves that all of it arrived.
DELIVER_SCRIPT = ('set -euC; umask 077; mkdir -p "$HOME/.claude"; cat > "$HOME/.claude/CLAUDE.md"; '
                  'cat "$HOME/.claude/CLAUDE.md"')


class TemplateError(ValueError):
    """A template that `start` refuses."""


@dataclasses.dataclass(frozen=True)
class Template:
    """The checked bytes of one template, and the options they set."""

    name: str
    files: dict[str, bytes]
    values: dict[str, Any]

    def record(self, sources: dict[str, str]) -> dict[str, Any]:
        """`run.json`'s `template`. `hash` is the SHA-256 of what `shasum -a 256 <each file, sorted>` prints."""
        files = {name: _sha(data) for name, data in sorted(self.files.items())}
        return {"name": self.name, "files": files, "sources": sources,
                "hash": _sha("".join(f"{sha}  {name}\n" for name, sha in files.items()).encode()),
                "instructions_reach": ["pm"] if INSTRUCTIONS in files else []}

    def save(self, run_dir: RunDir) -> None:
        """Keep the checked bytes in the run directory."""
        folder = run_dir.path / COPY_DIR
        folder.mkdir(mode=0o700)
        for name, data in self.files.items():
            write_atomic(folder / name, data)


def _sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _homes() -> list[str]:
    """The operator's home folder in each form it may be written in."""
    found = {os.path.expanduser("~"), pwd.getpwuid(os.getuid()).pw_dir}
    return sorted(h for h in found | {os.path.realpath(h) for h in found} if len(h) > 1 and h.startswith("/"))


def _plain(text: str) -> str:
    """`text` as the rules read it: a fullwidth letter or colon is the usual one. The lines stay the same."""
    if text.isascii():
        return text
    # One character at a time, as the order of many marks on one letter takes long.
    return "".join(unicodedata.normalize("NFKC", char) for char in VARIATION.sub("", text))


def problem(text: str) -> str | None:
    """The rule that `text` breaks and its line, never the text; else `None`."""
    def line(end: int) -> str:
        return f"in line {text.count(chr(10), 0, end) + 1}"

    if found := CONTROL.search(text):
        return f"a control character {line(found.start())}"
    for at, char in enumerate(text):
        if unicodedata.category(char) == "Cf" or HIDDEN.match(char):
            return f"a hidden character {line(at)}"
    text = _plain(text)
    homes = [("private-path", re.compile(re.escape(_plain(home)) + r"(?![\w.-])", re.IGNORECASE)) for home in _homes()]
    for name, rule in [*RULES, *homes]:
        if found := rule.search(text):
            return f"rule {name} {line(found.start())}"
    return None


def _read(folder: int, name: str) -> bytes:
    """The bytes of the regular file `name`; a link, a pipe or a file over its limit is refused."""
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=folder)
    except OSError as exc:
        raise TemplateError(f"template refused: {name} is missing, a link or not readable ({exc.strerror})") from None
    if not stat.S_ISREG(os.fstat(fd).st_mode):
        os.close(fd)
        raise TemplateError(f"template refused: {name} is not a regular file")
    with os.fdopen(fd, "rb") as handle:
        data = handle.read(LIMITS[name] + 1)
    if len(data) > LIMITS[name]:
        raise TemplateError(f"template refused: {name} is larger than {LIMITS[name]} bytes")
    return data


def _settings(text: str) -> dict[str, Any]:
    """The options of `template.toml`. No message repeats a key or a value that is not known to be harmless."""
    try:
        doc = tomllib.loads(text)
    except (ValueError, RecursionError) as exc:
        line = re.search(r"at line (\d+)", str(exc))
        raise TemplateError(f"template refused: {SETTINGS} is not valid TOML"
                            + (f" (line {line[1]})" if line else "")) from None
    if not doc.keys() <= KEYS:
        raise TemplateError(f"template refused: {SETTINGS} has a key that is not known; known: {', '.join(sorted(KEYS))}")
    for key, value in doc.items():
        if key in TEXTS:
            if not isinstance(value, str) or not TEXTS[key].fullmatch(value):
                raise TemplateError(f"template refused: {key} in {SETTINGS} is not a plain {key} text")
            if why := problem(value):               # an escape such as \u0041 hides it from the scan of the file
                raise TemplateError(f"template refused: {key} in {SETTINGS}: {why.partition(' in line')[0]}")
        elif isinstance(value, bool) or not isinstance(value, int if key in WHOLE else (int, float)) or not abs(value) < 1e10:
            raise TemplateError(f"template refused: {key} in {SETTINGS} is not a {'whole ' if key in WHOLE else ''}number")
    return {key: value if key in TEXTS or key in WHOLE else float(value) for key, value in doc.items()}


def load(path: str) -> Template:
    """Why: what is checked must be what is used, and nothing the user did not mean to send may go with it.
    What: the template in the folder `path`; `TemplateError` for any entry but the two files, and for a file that is
    missing, linked, too large, not UTF-8 text, not valid, or that breaks a rule.
    Test: `tests.test_template.RefusalTest`.
    """
    try:
        folder = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    except OSError as exc:
        raise TemplateError(f"template refused: the folder cannot be read ({exc.strerror})") from None
    try:
        found = set(os.listdir(folder)) - {IGNORED}
        for extra in sorted(found - LIMITS.keys()):
            shown = extra if SHOWN_NAME.fullmatch(extra) and not problem(extra) else "an entry whose name is not shown"
            raise TemplateError(f"template refused: it holds {shown}; only {SETTINGS} and {INSTRUCTIONS} are allowed"
                                + (" (agents are not supported yet)" if extra == "agents" else ""))
        files = {name: _read(folder, name) for name in LIMITS if name in found or name == SETTINGS}
    finally:
        os.close(folder)
    texts = {}
    for name, data in files.items():
        try:
            texts[name] = data.decode("utf-8")
        except UnicodeDecodeError:
            raise TemplateError(f"template refused: {name} is not UTF-8 text") from None
        if why := problem(texts[name]):
            raise TemplateError(f"template refused: {name}: {why}")
    name = os.path.basename(os.path.abspath(path))
    if not name.isprintable() or problem(name):
        raise TemplateError("template refused: the folder's own name has a control character or breaks a rule")
    return Template(name, files, _settings(texts[SETTINGS]))


def check_budget(args: argparse.Namespace, signer: dict[str, Any] | None) -> None:
    """Why: the signer enforces its own budget, so a lower one in a template would only label the record.
    What: `TemplateError` unless the run's budget is a number above 0 and the signer's (its `start` line; `None` for a
    run without a signer) is known and not above it.
    Test: `tests.test_template.BudgetTest`.
    """
    limit, allowed = _usd(str(args.budget_usd)), _usd((signer or {}).get("budget_usd"))
    if not limit:
        raise TemplateError("the budget of a run with a template must be a number above 0")
    if signer is not None and (allowed is None or allowed > limit):
        raise TemplateError(f"the budget is a hard cap with a template, but the signer allows {allowed or 'an unknown sum'}"
                            f"{' USD' if allowed else ''}, not at most the run's budget: start the signer with a lower --budget")


def deliver(state: dict[str, Any], run_dir: RunDir, node: Node) -> None:
    """Why: a run that says it used the template's instructions must have them, whole, before its first task.
    What: checks each file of the run's copy against `run.json`, sends `CLAUDE.md` to the node and compares what the
    node then has. Any failure is a `NodeError`, which fails the start.
    Test: `tests.test_template.DeliveryTest`.
    """
    if "template" not in state:
        return
    wanted, copies = state["template"]["files"], {}
    try:
        folder = os.open(run_dir.path / COPY_DIR, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    except OSError as exc:
        raise NodeError(f"the run's copy of the template cannot be read ({exc.strerror})") from None
    try:
        copies = {name: _read(folder, name) for name in wanted}
    except TemplateError as exc:
        raise NodeError(f"the run's copy of the template: {str(exc).removeprefix('template refused: ')}") from None
    finally:
        os.close(folder)
    if {name: _sha(data) for name, data in copies.items()} != wanted:
        raise NodeError("the run's copy of the template is not what start checked; nothing of it was sent")
    if INSTRUCTIONS not in copies:
        return
    try:
        proc = node.run(node.exec_argv(DELIVER_SCRIPT), copies[INSTRUCTIONS], NODE_CMD_TIMEOUT_S, env=node.home_env())
    except subprocess.TimeoutExpired:           # its text has the whole ssh command
        raise NodeError(f"the template's {INSTRUCTIONS} was not on the node after {NODE_CMD_TIMEOUT_S:.0f} s") from None
    if proc.stdout != copies[INSTRUCTIONS]:
        raise NodeError(f"the template's {INSTRUCTIONS} did not arrive on the node as it was sent")
