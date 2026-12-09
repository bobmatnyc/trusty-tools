"""Records the brief-id grammar goldens for tests/brief_ids_parity.rs (#12294 C2 slice 1).

Run: python3 -I gen.py <architect checkout> <freeze sha> > golden.json
Exports scripts/ at the freeze commit (freeze_source.py) and calls the frozen brief_ids.py on synthetic
inputs: the id predicates and the two shared patterns, number, b34, enc34, allocate, allocate_request, link,
and assign with request / link_to. Each world is a temp dir; no path from it is written. Every value is made up.
"""
import json
import os
import re
import shutil
import sys
import tempfile
from datetime import datetime, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import freeze_source  # noqa: E402

CHECKOUT, FREEZE = sys.argv[1], sys.argv[2]
SRC = freeze_source.extract(CHECKOUT, FREEZE)
sys.path.insert(0, SRC)
import brief_ids as b  # noqa: E402

CLOCK = 1796688000   # 2026-12-08T00:00:00Z
b._now = lambda: datetime.fromtimestamp(CLOCK, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def call(f, *a, **k):
    try:
        return {"ok": f(*a, **k)}
    except Exception as e:  # noqa: BLE001
        return {"err": f"{type(e).__name__}: {e}"}


IDS = ["B0000", "B00ff", "Bffff", "MB0000", "MB00ff", "MBffff", "MB000g", "MB00g0", "MBzzzz", "MB0azz",
       "MR0000", "MR00ff", "MRzzzz", "MR000g", "B00ff\n", "MB00ff\n", "MB000g\n", "MR0001\n",
       "", "B00g0", "MB00l0", "MBo000", "MR000", "mb000g", "XB0000", "MB0000x", "B000", "Bfffff",
       "MR00ff\n\n", " MB000g", "MB000G", "MB٠000"]


def ids():
    out = []
    for s in IDS:
        any_id = bool(b.ANY_ID_RE.match(s))
        out.append({"s": s, "any": any_id, "brief": bool(b.BRIEF_ID_RE.match(s)),
                    "request": bool(b.REQ_ID_RE.match(s)),
                    "prefixed": bool(re.fullmatch(b.PREFIXED_PATTERN, s)),
                    "token": bool(re.fullmatch(b.ID_PATTERN, s)),
                    "number": call(b.number, s) if any_id else None})
    return out


def row(i, **extra):
    return {"id": i, "path": f"local/briefs/{i.strip()}.md", "title": "T", "created": "2026-11-01T00:00:00Z",
            "project": "architect", **extra}


def reg_text(rows):
    return "".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows)


ALLOC = [("empty", [], []), ("old-mixed", ["B0003", "MB0010", "X1"], ["B0020.json", "MB0030.json"]),
         ("top-mbffff", ["MBffff"], []), ("legacy-bffff", ["Bffff"], []), ("media-bffff", [], ["Bffff.json"]),
         ("new-first", ["MB000g", "MB00ff"], []), ("skip-hex-run", ["MB0azz"], []), ("near-end", ["MBzzzy"], []),
         ("exhausted", ["MBzzzz"], []), ("requests-ignored", ["MR00zz", "MB0001"], []),
         ("newline-id", ["MB00ff\n"], [])]
REQ = [("empty", []), ("mixed", ["MR0009", "MB0zzz", "MR0001"]), ("hex-shaped", ["MR00ff"]),
       ("exhausted", ["MRzzzz"])]
TITLED = row("MB00ff", title="Café ✓")
LINK = [("pair", [row("MR0000"), row("MB000g")], "MR0000", "MB000g"),
        ("reversed", [row("MR0000"), row("MB000g")], "MB000g", "MR0000"),
        ("old-hex-non-ascii", [row("MR0001"), TITLED], "MB00ff", "MR0001"),
        ("relink", [row("MR0000", brief="MB000g"), row("MB000h"), row("MB000g", request="MR0000")], "MR0000", "MB000h"),
        ("legacy-b", [row("MR0002"), row("B0003")], "MR0002", "B0003"),
        ("two-briefs", [row("MB000g"), row("MB000h")], "MB000g", "MB000h"),
        ("two-requests", [row("MR0000"), row("MR0001")], "MR0000", "MR0001"),
        ("lowercase", [row("MR0000"), row("MB000g")], "mr0000", "MB000g"),
        ("missing-one", [row("MR0000")], "MR0000", "MB000g"),
        ("missing-both", [], "MR0000", "MB000g")]
F = "local/briefs/x.md"
ASSIGN = [("request-new", [], "# Ask\nbody\n", True, None),
          ("request-link", [row("MB000g")], "# Ask\n", True, "MB000g"),
          ("brief-link", [row("MR0000")], "# Plan\n", False, "MR0000"),
          ("brief-on-request-marker", [], "<!-- brief-id: MR0000 -->\n# MR0000: Ask\n", False, None),
          ("request-on-brief-marker", [], "<!-- brief-id: MB000g -->\n# MB000g: Plan\n", True, None),
          ("request-marked-unregistered", [], "<!-- brief-id: MR0003 -->\n# MR0003: Ask\n", True, None),
          ("request-path-known", [row("MB000g", path=F), row("MR0004", path=F)], "# Ask\n", True, None),
          ("link-missing", [], "# Ask\n", True, "MB0zzz")]


def world(reg_rows, media=(), files=None):
    w = os.path.realpath(tempfile.mkdtemp())
    os.makedirs(os.path.join(w, "local", "briefs"))
    reg = os.path.join(w, "local", "briefs", "registry.jsonl")
    media_dir = os.path.join(w, "local", "owner-queue", "media")
    if reg_rows:
        with open(reg, "w", encoding="utf-8") as f:
            f.write(reg_text(reg_rows))
    for m in media:
        os.makedirs(media_dir, exist_ok=True)
        open(os.path.join(media_dir, m), "w").close()
    for rel, text in (files or {}).items():
        with open(os.path.join(w, rel), "w", encoding="utf-8") as f:
            f.write(text)
    return w, reg, media_dir


def read(p):
    if not os.path.exists(p):
        return None
    with open(p, encoding="utf-8") as f:
        return f.read()


def main():
    out = {"clock": CLOCK, "ids": ids(), "patterns": {"prefixed": b.PREFIXED_PATTERN, "id": b.ID_PATTERN},
           "b34": [{"s": s, **call(b.b34, s)} for s in ["0000", "000g", "zzzz", "0azz", "00l0"]],
           "enc34": [{"v": v, **call(b.enc34, v)} for v in [0, 15, 16, 33, 34, 1155, 34 ** 4 - 1, 34 ** 4, -1]],
           "allocate": [], "allocate_request": [], "link": [], "assign": []}
    for name, reg_ids, media in ALLOC:
        w, reg, md = world([row(i) for i in reg_ids], media)
        out["allocate"].append({"name": name, "registry": reg_text([row(i) for i in reg_ids]), "media": media,
                                **call(b.allocate, reg, md)})
        shutil.rmtree(w)
    for name, reg_ids in REQ:
        w, reg, _ = world([row(i) for i in reg_ids])
        out["allocate_request"].append({"name": name, "registry": reg_text([row(i) for i in reg_ids]),
                                        **call(b.allocate_request, reg)})
        shutil.rmtree(w)
    for name, rows, a, c in LINK:
        w, reg, _ = world(rows)
        res = call(b.link, a, c, reg)
        out["link"].append({"name": name, "registry": reg_text(rows), "a": a, "b": c,
                            "result": res.get("err"), "after": read(reg)})
        shutil.rmtree(w)
    cwd = os.getcwd()
    for name, rows, text, request, link_to in ASSIGN:
        w, reg, md = world(rows, files={F: text})
        b.REPO = w
        os.chdir(w)
        res = call(b.assign, F, "demo", reg, md, request=request, link_to=link_to)
        os.chdir(cwd)
        out["assign"].append({"name": name, "registry": reg_text(rows), "text": text, "request": request,
                              "link_to": link_to, **({"ok": list(res["ok"])} if "ok" in res else res),
                              "after_registry": read(reg), "after_text": read(os.path.join(w, F))})
        shutil.rmtree(w)
    out["source"] = freeze_source.source(CHECKOUT, FREEZE, [], SRC)
    json.dump(out, sys.stdout, indent=1, ensure_ascii=False)
    sys.stdout.write("\n")


main()
