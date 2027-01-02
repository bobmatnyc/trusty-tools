"""Records the technical-level hook goldens from the bundled scripts (#12291).

Run: python3 -I gen_level_bundled.py <trusty-tools checkout> <bundled commit> > golden_level_bundled.json
Why: the bundled python/trusty-architect/scripts is the truth (#12433); the hook's level line was ported from the
Architect checkout, which labels it differently.
What: exports the bundled scripts at <bundled commit> (freeze_source.extract_bundled) and records, in process on a
fixed clock, technical_level.line() for each level and a few values outside LEVELS (`line`), and
pending_hook_dedupe.level_line() on the throttle cases gen_w3c2.py recorded before (`level`): the return and the
state file after. No owner name, path or live file is read or written.
#13855 (`hook`): the bundled build_output() step by step over a synthetic users directory (registry.json and
profiles), so a `[SECONDARY USER <name> via` prompt reads that user's level, never the owner's. Its sibling modules
are stubs: no pending items, no user state, no PM messages, and technical_level.read() returns the case's owner level.
Per step it records the additionalContext (None for no output) and, per case, the state file after. User names are
synthetic. `read_user`: technical_level.read_user() of one name over one profile text (no registry), for the profile
pattern's edges (IGNORECASE folds, line ends, backticks) and the name rule's trailing newline.
"""
import json
import os
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

TOOLS, BUNDLED = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract_bundled(TOOLS, BUNDLED)
sys.path.insert(0, SRC)
import pending_hook_dedupe as PHD  # noqa: E402
import technical_level  # noqa: E402

NOW = 1790000000.5
W = tempfile.mkdtemp()


def level_case(name, state, level):
    p = os.path.join(W, "st-" + name + ".json")
    if state is not None:
        with open(p, "w", encoding="utf-8") as f:
            f.write(json.dumps(state))
    try:
        r = {"ret": PHD.level_line(p, "s1", level, NOW)}
    except Exception as e:  # noqa: BLE001
        r = {"raises": type(e).__name__}
    after = None
    if os.path.exists(p):
        with open(p, encoding="utf-8") as f:
            after = f.read()
    r.update({"name": name, "state": None if state is None else json.dumps(state), "after": after,
              "args": {"level": level}})
    return r


def _stub(name, **fns):
    import types
    m = types.ModuleType(name)
    for k, v in fns.items():
        setattr(m, k, v)
    sys.modules[name] = m


# #13855: synthetic users; registry first, then the profile's "Technical level:" line, else DEFAULT.
REGISTRY = json.dumps({"users": [
    {"name": "testuser-a", "technical_level": "engineer"},
    {"name": "testuser-b"},
    {"name": "testuser-d", "technical_level": "wizard"},
    {"name": "testuser-e", "technical_level": None},
]})
PROFILES = {
    "testuser-b.md": "# testuser-b\n\n- Technical level: `vibe-coder`\n",
    "testuser-d.md": "Technical level: engineer\n",
    "testuser-e.md": "notes\nTechnical Level: SENIOR-ENGINEER\r\n",
    "testuser-f.md": "notes\nTechnical level:\n  non-technical\n",
}
USERS = dict(PROFILES, **{"registry.json": REGISTRY})


def P(prompt):
    return {"hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt": prompt}


T = {"hook_event_name": "PostToolUse", "session_id": "s1", "tool_name": "Bash"}


def hook_case(name, steps, owner="cto", users=None):
    """#13855: the bundled build_output() over `steps`, one shared state file, owner level `owner`."""
    users = USERS if users is None else users
    world = tempfile.mkdtemp(dir=W)
    udir = os.path.join(world, "users")
    os.makedirs(udir)
    for fn, text in users.items():
        with open(os.path.join(udir, fn), "w", encoding="utf-8", newline="") as f:
            f.write(text)
    PHD.STATE = os.path.join(world, "state.json")
    PHD.ROOT = world
    os.environ["ARCHITECT_OWNER_TURNS"] = os.path.join(world, "owner-turns.jsonl")
    technical_level.USERS_DIR = udir
    technical_level.read = lambda root=None: owner
    out = []
    for d in steps:
        o = PHD.build_output(d, NOW)
        out.append({"d": d, "context": o["hookSpecificOutput"]["additionalContext"] if o else None})
    after = None
    if os.path.exists(PHD.STATE):
        with open(PHD.STATE, encoding="utf-8") as f:
            after = f.read()
    return {"name": name, "owner_level": owner, "users": users, "steps": out, "after": after}


def hook_cases():
    _stub("owner_answers", pending=lambda qroot: [])
    sys.modules["user_state"] = None   # build_output's ImportError arm: no user state
    _stub("pm_cursor", inject_block=lambda now=None: "")
    a = "[SECONDARY USER testuser-a via slack req r1] status?"
    return [
        hook_case("owner-only", [P("please check the build"), T]),
        hook_case("secondary-registry", [P(a), T]),
        hook_case("secondary-profile", [P("[SECONDARY USER testuser-b via slack req r2] hi"), T]),
        hook_case("secondary-registry-invalid", [P("[SECONDARY USER testuser-d via slack req r3] hi")]),
        hook_case("secondary-registry-null", [P("[SECONDARY USER testuser-e via chat req r4] hi")]),
        hook_case("secondary-profile-multiline", [P("[SECONDARY USER testuser-f via chat req r5] hi")]),
        hook_case("secondary-unknown", [P("[SECONDARY USER testuser-z via chat req r6] hello"), T]),
        hook_case("secondary-unnamed", [P("[SECONDARY USER ] hello")]),
        hook_case("secondary-bracket-before-via", [P("[SECONDARY USER testuser-a] via slack")]),
        hook_case("secondary-bad-name", [P("[SECONDARY USER test user via chat req r7] hi")]),
        hook_case("secondary-long-name", [P("[SECONDARY USER " + "t" * 70 + " via chat req r8] hi")]),
        hook_case("secondary-leading-space", [P(" \n[SECONDARY USER testuser-a via slack req r9]\nx")]),
        hook_case("marker-second-line", [P("note\n[SECONDARY USER testuser-a via slack req r10] x")]),
        hook_case("owner-secondary-owner", [P("hello"), T, P(a), T, P("thanks"), T]),
        hook_case("two-secondaries", [P(a), P("[SECONDARY USER testuser-b via slack req r11] hi"), T]),
        hook_case("secondary-same-level-as-owner", [P("hello"), P(a), T], owner="engineer"),
        hook_case("secondary-bad-registry", [P("[SECONDARY USER testuser-b via slack req r12] hi")],
                  users={"registry.json": "{not json", "testuser-b.md": PROFILES["testuser-b.md"]}),
        hook_case("secondary-no-users-dir", [P(a)], users={}),
    ]


# #13855: (name, profile text or None) for read_user_cases().
PROFILE_EDGES = [
    ("testuser-p", "- Technical level: `cto`\n"),
    ("testuser-p", "* technical LEVEL:engineer"),
    ("testuser-p", "Technical level: engineer x\nTechnical level: pm\n"),
    ("testuser-p", "Technical level: `engineer\n"),
    ("testuser-p", "Technical level: \u017fx\nTechnical level: cto\n"),
    ("testuser-p", "TECHN\u0130CAL level: cto\n"),
    ("testuser-p", "Techn\u0131cal level: vibe-coder"),
    ("testuser-p", "notes\rTechnical level: engineer\r"),
    ("testuser-p", "  \n\n  -   Technical level:   senior-engineer   \n"),
    ("testuser-p", "Technical level: engineer \u00a0 \t"),
    ("testuser-p", "Technical level:"),
    ("testuser-p", "Technical level: -"),
    ("testuser-p", "x Technical level: cto"),
    ("testuser-p", "\ufeffTechnical level: cto"),
    ("testuser-p", None),
    ("testuser-p\n", "Technical level: cto\n"),
    ("testuser-p\n\n", "Technical level: cto\n"),
    ("-testuser", "Technical level: cto\n"),
    ("t" * 64, "Technical level: cto\n"),
    ("t" * 65, "Technical level: cto\n"),
]


def read_user_cases():
    """#13855: read_user(name, users_dir) over a users dir holding only `<name>.md` (when text is not None)."""
    out = []
    for name, text in PROFILE_EDGES:
        udir = tempfile.mkdtemp(dir=W)
        if text is not None:
            with open(os.path.join(udir, name + ".md"), "w", encoding="utf-8", newline="") as f:
                f.write(text)
        out.append({"name": name, "profile": text, "level": technical_level.read_user(name, udir)})
    return out


def main():
    lines = [{"level": v, "line": technical_level.line(v)}
             for v in list(technical_level.LEVELS) + ["", "wizard", "PM"]]
    level = [
        level_case("level-first", None, "engineer"),
        level_case("level-unknown", None, "wizard"),
        level_case("level-repeat", {"s1": {"fp": "x", "tl": "cto", "tl_last": NOW - 5}}, "cto"),
        level_case("level-after", {"s1": {"tl": "cto", "tl_last": NOW - 901, "us": "a"}}, "cto"),
        level_case("level-change", {"s1": {"tl": "pm", "tl_last": NOW - 5}}, "cto"),
    ]
    src = freeze_source.bundled_source(TOOLS, BUNDLED, ["pending_hook_dedupe.py", "technical_level.py"])
    hook = hook_cases()   # #13855: after `src`, which reads no stubbed module
    users = read_user_cases()
    json.dump({"bundled_source": src, "now": NOW, "line": lines, "level": level, "hook": hook, "read_user": users},
              sys.stdout, indent=1,
              ensure_ascii=False)
    sys.stdout.write("\n")
    shutil.rmtree(W, ignore_errors=True)


main()
