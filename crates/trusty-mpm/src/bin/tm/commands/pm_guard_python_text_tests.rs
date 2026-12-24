//! Unit rows for `pm_guard_python_text` (#12361). Nothing here is run.

use super::*;

/// A `*` run outside a string and a comment becomes spaces; one inside stays,
/// as does the format spec of an f-string field.
#[test]
fn only_a_star_outside_a_string_is_blanked_12361() {
    for (body, want) in [
        ("def f(self, *a): pass", "def f(self,  a): pass"),
        ("f(*args, **kw)", "f( args,   kw)"),
        ("x = [*a, {**b}]", "x = [ a, {  b}]"),
        ("g('*a', r\"*a\\\"*a\", *a)", "g('*a', r\"*a\\\"*a\",  a)"),
        ("'''*a\n'*a'\n''' + b*a", "'''*a\n'*a'\n''' + b a"),
        ("a  # *a 'open\nb(*a)", "a  # *a 'open\nb( a)"),
        ("f'*a {g(*a):*<9} {{*a'", "f'*a {g( a):*<9} {{*a'"),
        ("f\"{x[\"*a\"]}\" ; h(*a)", "f\"{x[\"*a\"]}\" ; h( a)"),
        ("rf'\\{*a}'", "rf'\\{ a}'"),
    ] {
        assert_eq!(blank_splats(body).as_deref(), Some(want), "{body}");
    }
}

/// Every shape the reader cannot place gives `None`.
#[test]
fn a_body_the_reader_cannot_read_is_none_12361() {
    let deep = "f'{".repeat(MAX_FIELD_DEPTH + 2);
    for body in [
        "f(*a) + 'open",
        "f(*a) + '''open'",
        "print('it's')",
        "x = [*a",
        "x = *a]",
        "!cat *a",
        "`cat *a`",
        "cat $x *a",
        "f'{*a'",
        "f'}' ; f(*a)",
        "f'{x:\"}' ; f(*a)",
        "f'\\N{BULLET}' ; f(*a)",
        "a \\ *b",
        "n\u{e9} = f(*a)",
        "# x\rf(*a)",
        "f(*a)\u{0}",
        "# -*- coding: utf-7 -*-\nf(*a)",
        "#!/usr/bin/python3\n# a coding note, fileencoding=cp1252\nf(*a)",
        deep.as_str(),
    ] {
        assert_eq!(blank_splats(body), None, "{body:?}");
        assert!(!starts_no_program(body), "{body:?}");
    }
    let utf8 = "# -*- coding: UTF-8 -*-\nf(*a)";
    assert!(blank_splats(utf8).is_some());
}

/// A body that only reads, edits and writes text is inert.
#[test]
fn a_text_edit_starts_no_program_12361() {
    for body in [
        "p='src/a.ts'\ns=open(p).read()\nopen(p,'w').write(s.replace('a', 'don\\'t'))",
        "import re, json\nfrom pathlib import Path\nPath('a').write_text('os.system')",
        "s = 'eval(x)'  # subprocess",
    ] {
        assert!(starts_no_program(body), "{body}");
    }
}

/// A body that names a way to a program, or builds one, is not inert.
#[test]
fn a_body_that_can_reach_a_program_is_not_inert_12361() {
    for body in [
        "import os",
        "import json, shutil",
        "from re import *; import \\\n  os",
        "from pathlib import os as p",
        "import pathlib\npathlib.os.popen(x)",
        "import sys\nsys.modules['o' + 's']",
        "import json.tool",
        "eval(x)",
        "getattr(x, y)",
        "x.__class__",
        "g.gi_frame",
        "f'{x}'",
    ] {
        assert!(!starts_no_program(body), "{body}");
    }
}
