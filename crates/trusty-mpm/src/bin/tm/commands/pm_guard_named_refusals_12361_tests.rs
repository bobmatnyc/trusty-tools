//! The three named false refusals of #12361 beside the refusals that bound
//! them: a Python edit read as a `gh api` DELETE, a printed note read as a
//! secret file, and a Python splat read as a glob. Every name is made up;
//! nothing here is run.

use std::path::Path;

use crate::commands::pm_guard_bash::evaluate_secret_file_copy_command;
use crate::commands::pm_guard_secret_read::evaluate_secret_file_read;
use crate::commands::pm_guard_secret_script::evaluate_script_body_secret_read;

/// The unified secret verdict for a Bash `command`.
fn secret(command: &str) -> Option<String> {
    evaluate_secret_file_read("Bash", Some(&serde_json::json!({ "command": command })))
}

/// The verdict of the copy rule, then of the unified secret rule.
fn copy_or_secret(command: &str) -> Option<String> {
    evaluate_secret_file_copy_command(command, Path::new("/repo")).or_else(|| secret(command))
}

/// The verdict on `python3 s.py` where `s.py` holds `body`.
fn python_script(body: &str) -> Option<String> {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::write(dir.path().join("s.py"), body).expect("write script");
    evaluate_script_body_secret_read("python3 s.py", dir.path())
}

/// A `python3` here-document with a quoted delimiter.
fn heredoc(body: &str) -> String {
    format!("python3 - <<'PY'\n{body}\nPY")
}

/// 🔴 REGRESSION (#12361 case A): a Python edit of `api.delete(…secrets…)`
/// text whose own escaped quote does not balance as shell is no DELETE.
#[test]
fn a_python_edit_with_an_escaped_quote_is_no_delete_12361() {
    for body in [
        "p='src/a.ts'\ns=open(p).read()\n\
         s=s.replace('api.delete(`/orgs/${org}/secrets/${name}`)', 'don\\'t')\n\
         open(p,'w').write(s)",
        // A comment and a docstring hold an odd quote too.
        "import re, pathlib\n\"\"\"It's an edit.\"\"\"\np = pathlib.Path('src/a.ts')  # don't stop\n\
         p.write_text(re.sub(r'x\\'', 'api.delete(`/orgs/${o}/secrets/${n}`)', p.read_text()))",
    ] {
        let command = heredoc(body);
        assert_eq!(secret(&command), None, "must allow: {command}");
    }
}

/// #12361 case A bound: a DELETE written out, and a Python body that can
/// start a program or that the guard cannot read, keep the refusal.
#[test]
fn a_delete_or_an_unread_python_body_still_refuses_12361() {
    const DELETE: &str = "-X DELETE repos/made-up-org/made-up-repo/actions/secrets/DEMO_NAME";
    let odd = "s = 'don\\'t'\n";
    let rows = [
        format!("gh api {DELETE}"),
        format!("bash <<'EOF'\ngh api {DELETE}\nEOF"),
        // The call spelled out in a body that does not lex as shell.
        heredoc(&format!("{odd}t = 'gh api {DELETE}'")),
        heredoc(&format!("{odd}t = 'curl {DELETE}'")),
        // A rewritten program word in a body that can start a program.
        heredoc(&format!("{odd}import os\nos.system('$C$R {DELETE}')")),
        heredoc(&format!(
            "{odd}import subprocess as p\np.run('$C$R {DELETE}', shell=True)"
        )),
        heredoc(&format!(
            "{odd}from os import popen as p\np('$C$R {DELETE}')"
        )),
        heredoc(&format!("{odd}__import__('o'+'s').system('$C$R {DELETE}')")),
        heredoc(&format!(
            "{odd}import pathlib\ngetattr(pathlib, 'o'+'s').system('$C$R {DELETE}')"
        )),
        heredoc(&format!(
            "{odd}exec(\"import o\" + \"s; o\" + \"s.system('$C$R {DELETE}')\")"
        )),
        heredoc(&format!("{odd}t = f\"{{run('$C$R {DELETE}')}}\"")),
        // Not Python the guard can read.
        heredoc(&format!("print('it's')\nt = '$C$R {DELETE}'")),
        // An unquoted delimiter expands; another interpreter is not classified.
        format!("python3 - <<PY\n{odd}t = '$C$R {DELETE}'\nPY"),
        format!("node - <<'JS'\nlet s = 'don\\'t'\nlet t = '$C$R {DELETE}'\nJS"),
        // The body is not the whole command: a file it writes can run.
        format!(
            "{}\nbash /tmp/x.sh",
            heredoc(&format!("{odd}t = '$C$R {DELETE}'"))
        ),
    ];
    let allowed: Vec<&String> = rows.iter().filter(|c| secret(c).is_none()).collect();
    assert!(allowed.is_empty(), "must refuse: {allowed:#?}");
}

/// 🔴 REGRESSION (#12361 case B): a note a lone `printf`/`echo` writes to a
/// file is text, whatever file names it mentions.
#[test]
fn a_printed_note_that_mentions_a_secret_name_is_no_copy_12361() {
    for command in [
        "printf '%s\\n' 'note: rotate the credentials and check the .env handling' > /tmp/q-note.txt",
        "echo 'note: rotate the credentials and check the .env handling' >> /tmp/q-note.txt",
        "printf '%s\\n' \"note: the settings are in app/.env\" > /tmp/q-note.txt",
    ] {
        assert_eq!(copy_or_secret(command), None, "must allow: {command}");
    }
}

/// #12361 case B bound: a command that reads the file, or that can hand the
/// text to another command, keeps the copy refusal.
#[test]
fn a_secret_file_reproduced_beside_a_printer_still_refuses_12361() {
    const NOTE: &str = "'note: rotate the credentials and check the .env handling'";
    let rows = [
        "cat /made-up-demo/app/.env > /tmp/q-copy.txt".to_string(),
        "cp /made-up-demo/app/.env /tmp/q-copy.txt".to_string(),
        "printf '%s\\n' \"$(cat /made-up-demo/app/.env)\" > /tmp/q-note.txt".to_string(),
        "printf '%s\\n' \"note: `cat /made-up-demo/app/.env`\" > /tmp/q-note.txt".to_string(),
        // One path-shaped word is a file name, not a note.
        "printf '%s\\n' /made-up-demo/app/.env > /tmp/q-note.txt".to_string(),
        // The note beside a real read, a second stage, or another program.
        format!("cat {NOTE} /made-up-demo/app/.env > /tmp/q-copy.txt"),
        format!("printf '%s\\n' {NOTE} /made-up-demo/app/.env > /tmp/q-note.txt"),
        format!("printf '%s\\n' {NOTE} > /tmp/q.sh; bash /tmp/q.sh"),
        format!("printf() {{ cat \"$2\"; }}; printf x {NOTE} > /tmp/q-note.txt"),
        format!("./printf '%s\\n' {NOTE} > /tmp/q-note.txt"),
        format!("env PATH=/tmp/x printf '%s\\n' {NOTE} > /tmp/q-note.txt"),
        // A quote in a comment hides the next line from the quote scan.
        format!("printf '%s\\n' {NOTE} > /tmp/q-note.txt # it's\ncat /made-up-demo/app/.env\n# '"),
    ];
    let cwd = Path::new("/repo");
    let allowed: Vec<&String> = rows
        .iter()
        .filter(|c| evaluate_secret_file_copy_command(c, cwd).is_none() && secret(c).is_none())
        .collect();
    assert!(allowed.is_empty(), "must refuse: {allowed:#?}");
}

/// 🔴 REGRESSION (#12361 case C): a Python splat is an operator before a
/// name, not a glob, wherever the code puts it.
#[test]
fn a_python_splat_is_no_glob_12361() {
    for body in [
        "class L:\n    def __enter__(self):\n        return self\n    \
         def __exit__(self, *a):\n        return False\n",
        "def f(*args, **kw):\n    return f(*args, **kw)\n",
        "f = lambda *a, **key: g(*a, k=1, **key)\n",
        "first, *a = [*a, 1]\nprint(*a, sep='')\n",
        "print(f\"{g(*a)!r:>{w}}\")\n",
        "def f(\n    x,\n    *a\n):\n    \"\"\"Don't stop.\"\"\"\n    return a  # it's done\n",
    ] {
        assert_eq!(python_script(body), None, "must allow: {body}");
    }
}

/// #12361 case C bound: a secret name or a glob in a string, a body the guard
/// cannot read as Python, and a glob in a shell script keep the refusal.
#[test]
fn a_glob_or_secret_name_in_a_script_still_refuses_12361() {
    for body in [
        "print(open(\".env\").read())\n",
        "import glob\nfor p in glob.glob(\"*a\"):\n    print(open(p).read())\n",
        "import glob\ndef f(*a):\n    return a\nfor p in glob.glob('*a'):\n    print(open(p).read())\n",
        "def f(*a):\n    return open('keys/app.pem').read()\n",
        "import os\nos.system(\"\"\"\ncat *a\n\"\"\")\n",
        "import os\nos.system(f'cat {d} *a')\n",
        // Not Python the guard can read: an open string, and a coding cookie.
        "def f(*a):\n    return 'x\n",
        "# coding: utf-7\ndef f(*a):\n    return a\n",
    ] {
        assert!(python_script(body).is_some(), "must refuse: {body}");
    }
    let dir = tempfile::tempdir().expect("dir");
    std::fs::write(dir.path().join("s.sh"), "#!/bin/bash\ncat *a\n").expect("write script");
    assert!(evaluate_script_body_secret_read("bash s.sh", dir.path()).is_some());
}
