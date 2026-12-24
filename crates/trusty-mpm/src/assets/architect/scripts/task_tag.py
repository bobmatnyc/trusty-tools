#!/usr/bin/env python3
"""task_tag.py: the Task-ID tag grammar shared by datg.py, pm_intake.py and task_pulse.py (stdlib only).

Why: the owner 2026-11-10: every Architect, PM and subagent prompt carries a Task ID, and hand-backs report
which task was worked on. Design review MB1047 and D09
(the owner: warn-only first, refuse after 14 days at 90%+ compliance, earliest 2026-11-24).
What: two shapes, one module.
  Loose token (prompts, relays; anywhere in the text): `Task: <id>` where <id> is an IL id `ar-T0b`
    (optionally `@MMDD`, the task's creation day) or a dashboard id `T93`. Tasks live at Architect/PM level
    only (the owner 2026-11-10): a subagent dispatch carries its parent's task id, a hand-back never creates a task,
    and unplanned work stacks on an existing task or waits.
  Strict pulse tag (hand-backs; the LAST non-empty line, fixed key order, single spaces around pipes):
    `Task: ar-T0b@1110 | done: <text> | est: <text> | remaining: <text> | pct: <n>`
    done, est, remaining and pct are each optional but keep that order; an IL id needs @MMDD there;
    a bare dashboard id (`T93`) does not. pct is 0-100 with an optional %.
Structured block (#11133, DOC-89 v1): one fenced `il` block of `key: value` lines; parse_block reads it and
  rejects on the first violation (never repairs, never masks a secret). parse_handback returns the block
  result when a block is present, else parse_pulse: the block wins, the legacy line stays accepted.
Mode: refuse (default, #13308) or warn: `[pm] task_ref_mode` in tm's config.toml, the one setting (#12897); tm's daemon
  and PM guard read it through the Rust tag_mode::mode_in, whose rules mode_in follows. $TASK_TAG_MODE and
  local/task-mode are removed: relay-check names each one still present on stderr and ignores it. A config.toml that
  cannot be read, or a setting mode_in refuses, is refuse with one stderr line naming the fault; only an explicit
  "warn" warns.
Misses are appended to inbox/task-compliance.jsonl. CLI: `relay-check` (scripts/relay.sh calls it before typing),
  `has-tag TEXT`, and `mode` (prints warn or refuse; relay.sh asks it when relay-check itself fails). relay-check passes only a ledger id (`Task: zz-T0x@0101`, `Task: zz-T0x`; not `T93`) and exempts by
  flag only: --urgent, --no-task (a framework cue) and --owner (the owner's own words). No text exempts a relay (#12897).
#12289: mode() (the Python API datg and the Architect's own relay.sh call) still reads $TASK_TAG_MODE, then
  local/task-mode, when the setting above is unset; mode_read and relay-check do not. VOICE_RE is the voice-relay tag
  for those callers; relay_check never reads it (relay.sh exempts only the owner's own tag).
Test: tests/test_task_tag.py, tests/test_il_block.py
"""
import argparse
import json
import os
import re
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

IL_ID = r"[a-z][a-z0-9]{1,7}-T[0-9a-km-np-z]{2}"   # #11135: base 34 (ids36.DIGIT_RE); hex ids still match
DASH_ID = r"T[0-9a-km-np-z]{2,4}"   # #12289: base 34, as IL_ID and the Rust is_dash_id
LOOSE_RE = re.compile(
    rf"(?<![\w-])Task:[ \t]*(?:(?P<il>{IL_ID})(?:@(?P<stamp>\d{{4}}))?|(?P<dash>{DASH_ID}))(?![\w@-])")
STRICT_RE = re.compile(
    rf"^Task: (?:(?P<il>{IL_ID})@(?P<stamp>\d{{4}})|(?P<dash>{DASH_ID}))"
    r"(?: \| done: (?P<done>[^|\n]{1,200}?))?"
    r"(?: \| est: (?P<est>[^|\n]{1,60}?))?"
    r"(?: \| remaining: (?P<remaining>[^|\n]{1,200}?))?"
    r"(?: \| pct: (?P<pct>\d{1,3})%?)?$")
# #12897: the relay check's ledger-only token: an IL id, optional @MMDD; never a dashboard id.
IL_REF_RE = re.compile(rf"(?<![\w-])Task:[ \t]*{IL_ID}(?:@\d{{4}})?(?![\w@-])")
# #12289: the voice-relay tag `[<name> via Codex`, for callers that exempt it; any marker name, no fixed owner.
VOICE_RE = re.compile(r"\[[A-Za-z][A-Za-z -]* via Codex")
GRAMMAR = "Task: <id>@<MMDD> | done: <text> | est: <text> | remaining: <text> | pct: <n>"
MODES = ("warn", "refuse")
DEFAULT_MODE = "refuse"   # #13308: TaskRefMode's compiled default in trusty-mpm (2.0.0 shipped warn)
SETTING = "[pm] task_ref_mode"
REFUSE_EXIT = 3   # relay-check exits 3 only for an explicit refusal; on any other failure relay.sh types nothing in refuse mode


def inbox():
    return os.environ.get("ARCHITECT_INBOX_DIR") or os.environ.get("SUPERVISOR_INBOX_DIR") or os.path.join(ROOT, "inbox")


def _spec(m):
    if m.group("il"):
        return {"kind": "il", "id": m.group("il"), "stamp": m.group("stamp")}
    return {"kind": "dash", "id": m.group("dash"), "stamp": None}


def find_tasks(text):
    """Every loose `Task: <id>` token in text, as [{kind: il|dash, id, stamp}]."""
    return [_spec(m) for m in LOOSE_RE.finditer(text or "")]


def has_task(text):
    return bool(LOOSE_RE.search(text or ""))


def parse_pulse(text):
    """('none', None) | ('reject', reason) | ('ok', tag). Strict: the tag is the last non-empty line.

    Why: models drop pipes, quote values or put the tag mid-text (MB1047 C5); a malformed tag must be
    counted and kept in a rejects file, never silently dropped.
    """
    lines = [ln.rstrip() for ln in (text or "").splitlines() if ln.strip()]
    if not lines:
        return "none", None
    last = lines[-1]
    if not last.startswith("Task:"):
        if any(ln.lstrip().startswith("Task:") and "|" in ln for ln in lines):
            return "reject", "tag is not the last line"
        return "none", None
    m = STRICT_RE.match(last)
    if not m:
        return "reject", "malformed tag (grammar: " + GRAMMAR + ")"
    spec = _spec(m)
    pct = m.group("pct")
    spec.update(done=m.group("done"), est=m.group("est"), remaining=m.group("remaining"),
                pct=min(100, int(pct)) if pct is not None else None, line=last)
    return "ok", spec


TAGLINE_RE = re.compile(
    rf"^Task:[ \t]*(?:{IL_ID}(?:@\d{{4}})?|{DASH_ID})(?:[ \t]*\|[ \t]*[a-z]+:[^|\n]*)*[ \t]*$")


def strip_tags(text):
    """Text without its pure tag lines (`Task: <id>` followed only by `| key: value` fields), so a tag never trips
    the pm_intake ruling test (`?`, which, choose). A `Task:` line carrying other prose is kept: it may be an ask."""
    return "\n".join(ln for ln in (text or "").splitlines() if not TAGLINE_RE.match(ln.strip()))


def mode_in(text):
    """(mode, None), (None, None) when nothing sets the key, or (None, reason) for a setting the scan cannot trust.

    #12897: the twin of the Rust tag_mode::mode_in, which tm's daemon and PM hook also call, so one file gives one
    mode everywhere. `#` and blank lines are skipped; a `[a.b]` header opens that table (`[[name]]` opens none); a key
    line `k.j = v` names `<table>.k.j`. The key is pm.task_ref_mode by a `[pm]` table, a dotted key or a
    `pm = { ... }` inline table; its value is one basic or literal string, `warn` or `refuse`, then nothing or a `#`
    comment. A leading BOM is dropped, and the lines a value spans (a multi-line array or a triple-quoted
    string, see _Open) are skipped, never read as headers or keys. A reason for a bad value, the key set twice, pm defined
    twice, a header with no closing `]`, or a value still open at the end of the text.
    """
    table, pm_defined, found, open_ = [], False, None, _Open()
    # #12968: a BOM is not whitespace, so it would hide the first `[pm]`.
    for raw in text.removeprefix("\ufeff").split("\n"):
        if open_.is_open():
            open_.feed(raw)
            continue
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("[["):
            table = None
            continue
        if line.startswith("["):
            name, sep, _ = line[1:].partition("]")
            if not sep:
                return None, f"the table header {line} has no closing ]"
            table = _key_path(name)
            if table == ["pm"]:
                if pm_defined:
                    return None, "the [pm] table is defined more than once"
                pm_defined = True
            continue
        key, sep, value = line.partition("=")
        if not sep:
            continue
        open_.feed(value)
        if table is None:
            continue
        path, value = table + _key_path(key), value.strip()
        if path == ["pm", "task_ref_mode"]:
            word = value
        elif path == ["pm"] and value.startswith("{"):
            if pm_defined:
                return None, "the [pm] table is defined more than once"
            pm_defined = True
            word = _inline_value(value)
            if word is None:
                continue
        else:
            continue
        mode, err = _mode_word(word)
        if err:
            return None, err
        if found:
            return None, f"{SETTING} is set more than once"
        found = mode
    if open_.is_open():
        return None, "a value (an array or a multi-line string) is not closed"
    return found, None


class _Open:
    """What a value leaves open at the end of a line: bracket depth and a multi-line string's closing delimiter.

    #12968: a header-looking line inside a multi-line array (`[1, 2],`) or a triple-quoted string (`[pm]`) is value
    text; read as a header it moves the scan to another table and `refuse` degrades to `warn`. Twin of the Rust
    tag_mode::Open."""

    def __init__(self):
        self.depth, self.string = 0, None

    def is_open(self):
        return self.depth > 0 or self.string is not None

    def feed(self, text):
        i = 0
        while i < len(text):
            c = text[i]
            if self.string:
                if self.string == '"' * 3 and c == "\\":
                    i += 2
                elif text.startswith(self.string, i):
                    self.string, i = None, i + 3
                else:
                    i += 1
                continue
            if c == "#":
                return
            if c in "\"'":
                if text.startswith(c * 3, i):
                    self.string, i = c * 3, i + 3
                    continue
                i += 1
                while i < len(text) and text[i] != c:
                    i += 2 if c == '"' and text[i] == "\\" else 1
            elif c in "[{":
                self.depth += 1
            elif c in "]}":
                self.depth = max(0, self.depth - 1)
            i += 1


def _key_path(key):
    """A dotted key's parts, each stripped and with one pair of quotes removed."""
    out = []
    for part in key.split("."):
        part = part.strip()
        if len(part) >= 2 and part[0] == part[-1] and part[0] in "\"'":
            part = part[1:-1]
        out.append(part)
    return out


def _inline_value(value):
    """The task_ref_mode value inside a `{ ... }` inline table, or None."""
    body = value[1:]
    end = body.rfind("}")
    if end >= 0:
        body = body[:end]
    for pair in body.split(","):
        key, sep, val = pair.partition("=")
        if sep and _key_path(key) == ["task_ref_mode"]:
            return val.strip()
    return None


def _mode_word(value):
    bad = (None, f'{SETTING} is {value}, not "warn" or "refuse"')
    if not value or value[0] not in "\"'":
        return bad
    inner, sep, rest = value[1:].partition(value[0])
    rest = rest.strip()
    if not sep or (rest and not rest.startswith("#")) or inner not in MODES:
        return bad
    return inner, None


def _removed(name):
    return f"task_tag: {name} is removed and ignored; set {SETTING} in tm's config.toml"


def mode_read():
    """(mode, notes): `[pm] task_ref_mode` from tm's config.toml, and the stderr lines the read owes (#12897).

    notes holds one line per removed setting present ($TASK_TAG_MODE non-empty, then local/task-mode), then one line
    for a config dir that does not resolve, a file that cannot be read or a malformed value; each of those is refuse.
    An absent file or key is refuse, silently (#13308).
    """
    notes = []
    if os.environ.get("TASK_TAG_MODE"):
        notes.append(_removed("TASK_TAG_MODE"))
    if os.path.exists(os.path.join(ROOT, "local", "task-mode")):
        notes.append(_removed("local/task-mode"))
    unread = f"task_tag: tm's config.toml could not be read; {SETTING} uses the default ({DEFAULT_MODE})"
    try:
        with open(config_file(), encoding="utf-8") as f:
            text = f.read()
    except FileNotFoundError:
        return DEFAULT_MODE, notes
    except (OSError, ValueError):   # ValueError: architect_config.ConfigError, or bytes that are not UTF-8
        return DEFAULT_MODE, notes + [unread]
    word, err = mode_in(text)
    if err:
        notes.append(f"task_tag: {err}; using the default ({DEFAULT_MODE})")
    return word or DEFAULT_MODE, notes


def config_file():
    """tm's config.toml: `<config dir>/.trusty-mpm/config.toml`; raises architect_config.ConfigError."""
    import architect_config   # lazy: only a mode read pays the import
    return os.path.join(architect_config.install_mpm_root(), "config.toml")


def mode(override=None):
    """refuse (default) or warn: a caller's override (relay-check passes the mode it already read), else
    `[pm] task_ref_mode` (mode_read; its notes are dropped here), else $TASK_TAG_MODE, then local/task-mode."""
    if override in MODES:
        return override
    legacy = _legacy_mode()   # #12289: the setting wins when set; else the legacy sources, as the live copy read them
    if legacy and not _config_sets_mode():
        return legacy
    return mode_read()[0]


def _config_sets_mode():
    """True when tm's config.toml names a valid task_ref_mode; a fault or an absent key is False."""
    try:
        with open(config_file(), encoding="utf-8") as f:
            return mode_in(f.read())[0] is not None
    except (OSError, ValueError):
        return False


def _legacy_mode():
    """#12289: $TASK_TAG_MODE, then the one word in local/task-mode, for mode() only; None when neither is a mode."""
    env = os.environ.get("TASK_TAG_MODE")
    if env in MODES:
        return env
    try:
        with open(os.path.join(ROOT, "local", "task-mode"), encoding="utf-8") as f:
            word = f.read().strip()
    except OSError:
        return None
    return word if word in MODES else None


def log_miss(kind, reason, who=""):
    """Append one compliance line (kind dispatch|relay); never raises."""
    try:
        os.makedirs(inbox(), exist_ok=True)
        rec = {"ts": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "kind": kind, "who": who, "reason": reason}
        with open(os.path.join(inbox(), "task-compliance.jsonl"), "a", encoding="utf-8") as f:
            f.write(json.dumps(rec, ensure_ascii=False) + "\n")
    except OSError:
        pass


def has_task_ref(text):
    """A ledger `Task: <id>` token anywhere in text (the Rust task_ref with TaskAnchor::Token); never `T93`."""
    return bool(IL_REF_RE.search(text or ""))


def relay_check(text, kind="", urgent=False, no_task=False, session="", mode_override=None, owner=False):
    """(exit code, message) for a relay. Refuses only a task-assign relay with no ledger Task token in refuse mode.

    #12897: exemption is by flag only: urgent, no_task (a framework cue), owner (the owner's own words), or a kind
    other than task-assign. Those never refuse and are not logged. The text never exempts a relay.
    """
    if urgent or no_task or owner or kind != "task-assign":
        return 0, ""
    if has_task_ref(text):
        return 0, ""
    log_miss("relay", "task-assign relay without a Task token", session)
    msg = "relay has no 'Task: <id>' token (task-assign relays carry one; --no-task to override)"
    if mode(mode_override) == "refuse":
        return 1, "REFUSED: " + msg
    return 0, "WARN: " + msg


# ---- structured IL block (DOC-89 v1, #11133 phase 1) ------------------------------------------------
# #11133: phase 1 parses the block beside the legacy line; no hook enforces it yet (DOC-89 section 12).

BLOCK_ID = r"[a-z][a-z0-9]{1,7}-[GDAT][0-9a-km-np-z]{2}"   # #11135: base 34; hex ids still match
BLOCK_ID_RE = re.compile(rf"^{BLOCK_ID}$")
BLOCK_FENCE_RE = re.compile(r"^(`{3,}|~{3,})[ \t]*il[ \t]*$")
BLOCK_LINE_RE = re.compile(r"^([a-z]+): (.+)$")
BLOCK_REQUIRED = ("goal", "task", "done", "pct", "next")
BLOCK_SINGLE = BLOCK_REQUIRED + ("est", "remaining", "open", "error", "feedback")
BLOCK_REPEAT = ("new", "evidence")
BLOCK_LINE_MAX = 240
BLOCK_DONE_MAX = 200
BLOCK_NEW_RE = re.compile(r"^(?P<type>[DA]) (?P<title>[^|]+?)(?: \| (?P<k>opts|decided): (?P<v>.+))?$")


def _fence_close(fence):
    """The closing-fence pattern for an opening fence: the same character, at least as many, nothing after."""
    return re.compile(rf"^{re.escape(fence[0])}{{{len(fence)},}}[ \t]*$")


def find_block(text):
    """(start, body_lines, error). start is None when text holds no `il` fence; error names an unclosed or
    second block. Pure. Lines keep no trailing whitespace."""
    lines = [ln.rstrip() for ln in (text or "").splitlines()]
    found, i = None, 0
    while i < len(lines):
        m = BLOCK_FENCE_RE.match(lines[i].strip())
        if not m:
            i += 1
            continue
        close = _fence_close(m.group(1))
        j = next((k for k in range(i + 1, len(lines)) if close.match(lines[k].strip())), None)
        if j is None:
            return (found or (i, None))[0], None, "il block has no closing fence"
        if found is not None:
            return found[0], None, "more than one il block"
        found = (i, lines[i + 1:j])
        i = j + 1
    return (found[0], found[1], None) if found else (None, None, None)


# C0 controls, DEL and C1 controls; ESC is \x1b, inside the C0 range.
BLOCK_CTRL_RE = re.compile(r"[\x00-\x1f\x7f-\x9f]")
# Token-shaped dashboard_mask rules only. auth, bearer, secret and base64 match prose ("bearer token",
# "trusty-secrets =>") and are left out (#11133).
BLOCK_TOKEN_SHAPES = ("gh-token", "api-key", "aws-key", "google-key", "slack-token", "jwt", "url-credentials")


def _secret_shape(value):
    """The name of the first token shape in value, or None.

    Why: a block that carries a credential is rejected, never masked (#11133), but prose about secrets
    ("fixed bearer token parsing", "cargo test -p trusty-secrets") is grammar-valid and must parse.
    What: searches the raw value, unstripped, with the named token-shaped subset of dashboard_mask's rules
    (BLOCK_TOKEN_SHAPES) plus its PEM armor pattern. A named subset, not architect_leak_patterns.txt: that
    table lives outside the bundled subproject and its SECRET class covers only GitHub and sk- keys.
    Test: test_a_token_shape_is_rejected_by_its_own_name, test_prose_about_secrets_parses_ok
    """
    import dashboard_mask   # lazy: only a block with content pays the import
    if dashboard_mask._ARMOR.search(value):
        return "pem"
    for shape, rx, _ in dashboard_mask._RULES:
        if shape in BLOCK_TOKEN_SHAPES and rx.search(value):
            return shape
    return None


def _check_id(value, letters, key):
    if not BLOCK_ID_RE.match(value) or value.split("-")[1][0] not in letters:
        return f"{key}: bad id {value!r} (want <code>-<{'|'.join(letters)}><b34x2>, code [a-z][a-z0-9]{{1,7}})"
    return None


def _parse_new(value):
    """{type, title, opts: [{l, rec}], decided} for one `new:` value, or a reason string."""
    m = BLOCK_NEW_RE.match(value)
    if not m:
        return "new: want 'D|A <title> | opts: a*; b' or 'D <title> | decided: <option> @ <cite>'"
    item = {"type": m.group("type"), "title": m.group("title").strip(), "opts": [], "decided": None}
    if m.group("k") == "opts":
        opts = [o.strip() for o in m.group("v").split(";")]
        if any(not o or o == "*" for o in opts):
            return "new: an empty option in opts"
        item["opts"] = [{"l": o.rstrip("*").rstrip(), "rec": o.endswith("*")} for o in opts]
        if sum(o["rec"] for o in item["opts"]) > 1:
            return "new: more than one recommended option (*)"
    elif m.group("k") == "decided":
        item["decided"] = m.group("v").strip()
    return item


def parse_block(text):
    """('none', None) | ('reject', first violation) | ('ok', record) for the one fenced `il` block in text.

    Why: DOC-89 v1 (#11133): every PM turn and agent handback carries one `il` block that scripts parse
    directly; a block that breaks the grammar is rejected with its first violation, never repaired.
    What: finds the fence (``` or ~~~, info string `il`), then reads each non-blank body line as `key: value`
    (DOC-89 section 7). Rejects, in line order: a control character, a line outside the grammar or an unknown key, a repeated
    singleton, a line over 240 characters (`done` over 200), a bad id (goal G, task T with @MMDD, open D/A),
    pct not an integer 0-100, a malformed `new`, a token-shaped secret (_secret_shape); then a missing
    required key. The record has parse_pulse's fields (kind "il", id, stamp, done, est, remaining, pct, line)
    plus source "block", goal, next, open (list), new (list of items), evidence (list), error and feedback.
    Unlike parse_pulse, pct is rejected out of range, never clamped.
    Test: tests/test_il_block.py
    """
    start, body, err = find_block(text)
    if start is None:
        return "none", None
    if err:
        return "reject", err
    seen = {}
    for n, line in enumerate(body, 1):
        if not line.strip():
            continue
        if BLOCK_CTRL_RE.search(line):   # #11133: an escape can hide a token from any later check
            return "reject", f"line {n}: control character (C0, C1 or ESC); remove it"
        m = BLOCK_LINE_RE.match(line)
        if not m:
            return "reject", f"line {n}: not 'key: value' (key, colon, one space)"   # never echo: may hold a secret
        key, value = m.group(1), m.group(2).strip()
        if key not in BLOCK_SINGLE and key not in BLOCK_REPEAT:
            return "reject", f"line {n}: unknown key {key!r}"
        if key in BLOCK_SINGLE and key in seen:
            return "reject", f"line {n}: repeated key {key!r}"
        if len(line) > BLOCK_LINE_MAX:
            return "reject", f"line {n}: {key} is {len(line)} characters (max {BLOCK_LINE_MAX})"
        if not value:
            return "reject", f"line {n}: {key} is empty"
        shape = _secret_shape(value)
        if shape:
            return "reject", f"line {n}: {key} holds a secret-shaped span ({shape}); remove it, never mask it"
        bad = None
        if key == "done" and len(value) > BLOCK_DONE_MAX:
            bad = f"done is {len(value)} characters (max {BLOCK_DONE_MAX})"
        elif key == "goal":
            bad = _check_id(value, "G", "goal")
        elif key == "task":
            tid, at, stamp = value.partition("@")
            bad = _check_id(tid, "T", "task") or (None if at and re.fullmatch(r"\d{4}", stamp) else
                                                   f"task: want <id>@MMDD, got {value!r}")
        elif key == "pct":
            bad = None if re.fullmatch(r"\d{1,3}", value) and int(value) <= 100 else \
                f"pct must be an integer 0-100, got {value!r}"
        elif key == "open":
            bad = next((_check_id(i, "DA", "open") for i in value.split() if _check_id(i, "DA", "open")), None)
        elif key == "new":
            item = _parse_new(value)
            bad, value = (item, value) if isinstance(item, str) else (None, item)
        if bad:
            return "reject", f"line {n}: {bad}"
        if key in BLOCK_REPEAT:
            seen.setdefault(key, []).append(value)
        else:
            seen[key] = value
    missing = [k for k in BLOCK_REQUIRED if k not in seen]
    if missing:
        return "reject", f"missing required key {missing[0]!r}"
    tid, _, stamp = seen["task"].partition("@")
    return "ok", {"kind": "il", "id": tid, "stamp": stamp, "done": seen["done"], "est": seen.get("est"),
                  "remaining": seen.get("remaining"), "pct": int(seen["pct"]),
                  "line": "\n".join(ln for ln in body if ln.strip()), "source": "block", "goal": seen["goal"],
                  "next": seen["next"], "open": seen.get("open", "").split(), "new": seen.get("new", []),
                  "evidence": seen.get("evidence", []), "error": seen.get("error"), "feedback": seen.get("feedback")}


def parse_handback(text):
    """The block result when text holds a fenced `il` block, else parse_pulse(text) (#11133, DOC-89 section 9).

    The block wins over a legacy `Task:` last line in the same text; a text with only the legacy line keeps
    the legacy parse (no flag day). Same ('none'|'reject'|'ok', ...) pair as both parsers.
    Test: tests/test_il_block.py
    """
    if find_block(text)[0] is not None:
        return parse_block(text)
    return parse_pulse(text)


def main(argv=None):
    ap = argparse.ArgumentParser(prog="task_tag.py")
    sub = ap.add_subparsers(dest="verb", required=True)
    rc = sub.add_parser("relay-check")
    rc.add_argument("--kind", default="")
    rc.add_argument("--urgent", action="store_true")
    rc.add_argument("--no-task", action="store_true")
    rc.add_argument("--owner", action="store_true")
    rc.add_argument("--session", default="")
    rc.add_argument("text")
    ht = sub.add_parser("has-tag")
    ht.add_argument("text")
    sub.add_parser("mode")   # #12897: relay.sh's failure arm asks the mode alone
    a = ap.parse_args(argv)
    if a.verb == "has-tag":
        return 0 if has_task(a.text) else 1
    if a.verb == "mode":
        word, notes = mode_read()
        for note in notes:
            print(note, file=sys.stderr)
        print(word)
        return 0
    word, notes = mode_read()   # #12897: the one setting; a removed one is named
    for note in notes:
        print(note, file=sys.stderr)
    code, msg = relay_check(a.text, a.kind, a.urgent, a.no_task, a.session, mode_override=word, owner=a.owner)
    if msg:
        print(msg, file=sys.stderr)
    return REFUSE_EXIT if code == 1 else code


if __name__ == "__main__":
    sys.exit(main())
