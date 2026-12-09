"""Writes src/chat/ucat.rs: the Cf and Cn code-point ranges of this Python's unicodedata.

Run from the repository root: python3 crates/trusty-architect/tests/fixtures/chat/gen_ucat.py
"""
import os
import unicodedata

OUT = os.path.join(os.path.dirname(__file__), "..", "..", "..", "src", "chat", "ucat.rs")


def ranges(cat):
    out, start = [], None
    for cp in range(0x110000):
        ok = unicodedata.category(chr(cp)) == cat
        if ok and start is None:
            start = cp
        if not ok and start is not None:
            out.append((start, cp - 1))
            start = None
    if start is not None:
        out.append((start, 0x10FFFF))
    return out


def table(name, rs, doc):
    s = f"/// {doc}\n#[rustfmt::skip]\npub(crate) const {name}: &[(u32, u32)] = &[\n"
    for i in range(0, len(rs), 4):
        s += "    " + " ".join("(0x%X, 0x%X)," % r for r in rs[i:i + 4]) + "\n"
    return s + "];\n"


HEAD = f"""//! Unicode general categories Cf and Cn as Python sees them (Unicode {unicodedata.unidata_version}).
//!
//! Why: `chat_blobs.clean_name` drops every category-C character and
//! `chat_thr.clean_name` every Cc and Cf one; Rust std has no category table.
//! What: inclusive code-point ranges, generated (do not edit) by
//! `python3 crates/trusty-architect/tests/fixtures/chat/gen_ucat.py`.
//! Test: `chat_blobs_match_python`, `chat_thr_matches_python`.

"""

with open(OUT, "w", encoding="utf-8") as f:
    f.write(HEAD + table("CF", ranges("Cf"), "Format characters (Cf).") + "\n"
            + table("CN", ranges("Cn"), "Unassigned code points (Cn)."))
