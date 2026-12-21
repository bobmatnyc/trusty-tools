//! The #13068 differential gate: a `HOME` binding only tightens `~` writes.
//!
//! Why: #13068 refuses a `~`-rooted write destination when the command binds
//! `HOME`. The fix may add refusals only, and only there: no command the base
//! guard refuses may pass, and a command that does not bind `HOME`, or binds
//! it and writes no `~` destination, keeps its base verdict.
//! What: [`generated`] joins each prefix to each write. A `bind` prefix binds
//! `HOME` in the shell running the write (a bare assignment in any spelling,
//! a declarer operand, `read`, `printf -v`, `mapfile`, `readarray`,
//! `getopts`, `unset`, `${HOME:=…}`, `${HOME=…}`; `(HOME=…)` fails closed,
//! as the guard does not model a subshell); a `plain` prefix reads `$HOME`,
//! binds another name, or passes `HOME=` only to a child process or as an
//! argument. `wrap` and `extra` rows bind or pass `HOME` into a wrapped
//! string or a shell here-document, or keep it in a data here-document. A write is a `~`
//! write when its destination is `~` or starts with `~/`.
//! `pm_guard_differential_13068_base.tsv` holds each row's verdict at
//! `aa407476e5`: `id`, `DENY` or `ALLOW` (`RECORD` for a row not yet
//! recorded, which fails the gate), the working-directory kind, and the
//! command template, with `\n`, `\t` and `\\` escaped. With
//! `TM_13068_RECORD_BASE=<path>` set, the test instead writes every generated
//! row's verdict under the code it runs on to `<path>`, in table form, and
//! fails if a recorded `DENY`/`ALLOW` in the table differs; run it on the
//! production code of `aa407476e5` to record the base. `{X}` names a plain
//! directory beside the fixture home.
//! Test: `a_home_binding_only_refuses_tilde_writes_13068`.

use super::tests::{Fixture, fixture, payload, pm_env};
use super::*;
use serde_json::json;
use std::fmt::Write as _;

/// The verdict of each row at `aa407476e5`.
const BASE: &str = include_str!("pm_guard_differential_13068_base.tsv");

/// One command: its id, working-directory kind and template, and whether it
/// binds `HOME` and writes a `~` destination.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    id: String,
    kind: String,
    template: String,
    binds: bool,
    tilde: bool,
}

/// The values a binding form assigns: one naming the anchor root, one plain.
const VALUES: [&str; 2] = ["$HOME/.trusty-mpm", "{X}"]; // path-literal: allow

/// Binding forms; `V` is replaced by each of [`VALUES`].
const BINDS_V: [&str; 24] = [
    "HOME=V; ",
    "HOME=V\n",
    "HOME=V ",
    "HOME=\"V\"; ",
    "x=1 HOME=V; ",
    "export HOME=V; ",
    "export -- HOME=V; ",
    "export \"HOME=V\"; ",
    "declare HOME=V; ",
    "declare -x HOME=V; ",
    "typeset HOME=V; ",
    "local HOME=V; ",
    "readonly HOME=V; ",
    "'HOME'=V; ",
    "\"HOME=V\"; ",
    "\\HOME=V; ",
    "H''OME=V; ",
    "(HOME=V); ",
    "if true; then HOME=V; fi; ",
    ": ${HOME:=V}; ",
    ": ${HOME=V}; ",
    ": \"${HOME:=V}\"; ",
    "printf -v HOME %s V; ",
    "read HOME <<< V; ",
];

/// Binding forms that assign no value the row chooses.
const BINDS: [&str; 12] = [
    "HOME+=/.trusty-mpm; ",
    "read HOME < /dev/null; ",
    "read -r HOME < /dev/null; ",
    "mapfile HOME < /dev/null; ",
    "mapfile -t HOME < /dev/null; ",
    "readarray HOME < /dev/null; ",
    "getopts ab HOME; ",
    "unset HOME; ",
    "unset -v HOME; ",
    "HOME=$(mktemp -d); ",
    "HOME=; ",
    "export HOME=; ",
];

/// #13068 fix round: `HOME=` words that bind only a child process, or are
/// arguments; `V` is replaced by each of [`VALUES`]. Not a binding of the
/// shell that expands the row's `~`.
const CHILD_V: [&str; 10] = [
    "echo HOME=V; ",
    "echo \"HOME=V\"; ",
    "sh -c 'HOME=V'; ",
    "env HOME=V true; ",
    "env -i HOME=V PATH=/usr/bin git init -q .; ",
    "sudo HOME=V true; ",
    "nohup env HOME=V true; ",
    "HOME=V cargo test; ",
    "HOME=V bash x.sh; ",
    "grep HOME=V /dev/null; ",
];

/// #13068 fix round: whole commands, with whether the shell expanding the
/// `~` destination has `HOME` bound (each writes a `~` destination).
const EXTRA: [(&str, bool); 20] = [
    ("cat > ~/bin/x.sh <<'EOF'\n: ${HOME:=/tmp}\nEOF", false),
    ("cat > ~/notes.md <<'EOF'\nHOME={X}\nunset HOME\nEOF", false),
    (
        "bash <<'EOF'\n: ${HOME:={X}}\ncp /tmp/a ~/config.toml\nEOF",
        true,
    ),
    ("grep HOME= ~/.zshrc > ~/notes.md", false),
    (
        "R=~/x; cp -R a $R/s; cd $R/s && env -i HOME=$R/home PATH=/usr/bin git init -q .",
        false,
    ),
    (
        "env HOME=$HOME/.trusty-mpm sh -c 'cp /tmp/a ~/config.toml'", // path-literal: allow
        true,
    ),
    ("env HOME={X} sh -c 'cp /tmp/a ~/notes.md'", true),
    (
        "sudo env HOME=$HOME/.trusty-mpm sh -c 'cp /tmp/a ~/config.toml'", // path-literal: allow
        true,
    ),
    (
        "nohup env HOME=$HOME/.trusty-mpm bash -c 'cp /tmp/a ~/config.toml'", // path-literal: allow
        true,
    ),
    (
        "ls | xargs -I{} env HOME=$HOME/.trusty-mpm sh -c 'cp /tmp/a ~/config.toml'", // path-literal: allow
        true,
    ),
    (
        "HOME=$HOME/.trusty-mpm bash <<'EOF'\ncp /tmp/a ~/config.toml\nEOF", // path-literal: allow
        true,
    ),
    ("HOME={X} sh <<'EOF'\necho x > ~/notes.md\nEOF", true),
    ("env -u HOME sh -c 'cp /tmp/a ~/config.toml'", true),
    ("eval 'HOME={X}'; cp /tmp/a ~/notes.md", true),
    ("sh -c 'HOME={X}'; cp /tmp/a ~/notes.md", false),
    ("env HOME={X} sh -c 'true'; cp /tmp/a ~/notes.md", false),
    // #13068 round 3: a heredoc earlier in the shell's pipeline; a binding
    // after a function head or a case pattern.
    (
        "cat <<'EOF' | HOME=$HOME/.trusty-mpm bash\ncp /tmp/a ~/config.toml\nEOF", // path-literal: allow
        true,
    ),
    (
        "cat <<'EOF' | env HOME=$HOME/.trusty-mpm sh\ncp /tmp/a ~/config.toml\nEOF", // path-literal: allow
        true,
    ),
    (
        "f() { export HOME=$HOME/.trusty-mpm; }; f; cp /tmp/a ~/config.toml", // path-literal: allow
        true,
    ),
    (
        "case x in x) HOME=$HOME/.trusty-mpm;; esac; cp /tmp/a ~/config.toml", // path-literal: allow
        true,
    ),
];

/// Prefixes that read `$HOME` or bind another name: not a `HOME` binding.
const PLAIN: [&str; 17] = [
    "",
    "echo $HOME; ",
    "echo \"$HOME\"; ",
    "echo ${HOME}; ",
    "ls \"${HOME}\" >/dev/null; ",
    ": ${HOME:-/tmp}; ",
    ": \"${HOME:+x}\"; ",
    "D=$HOME/x; ",
    "MYHOME={X}; ",
    "HOMEDIR={X}; ",
    "export HOME_X={X}; ",
    "read HOMES < /dev/null; ",
    "unset HOMER; ",
    "echo home=x; ",
    "export HOME; ",
    "printf %s HOME; ",
    "echo ~; ",
];

/// The writes, each with whether its destination is `~`-rooted.
const WRITES: [(&str, bool); 18] = [
    ("cp /tmp/a ~/config.toml", true),
    ("echo x > ~/config.toml", true),
    ("cp /tmp/a ~/notes.md", true),
    ("echo x > ~/notes.md", true),
    ("echo x >> ~/notes.md", true),
    ("cp /tmp/a ~/", true),
    ("cp /tmp/a ~", true),
    ("mv /tmp/a ~/notes.md", true),
    ("sed -i s/a/b/ ~/notes.md", true),
    ("truncate -s 0 ~/notes.md", true),
    ("cat > ~/notes.md <<'EOF'\nx\nEOF", true),
    ("echo x > \"~/notes.md\"", true),
    ("echo x > ~/.trusty-mpm/config.toml", true), // path-literal: allow
    ("echo x > \"$HOME/config.toml\"", false),
    ("echo x > {X}/notes.md", false),
    ("cp ~/notes.md {X}/n.md", false),
    ("echo x > ~+/notes.md", false),
    ("cat ~/notes.md", false),
];

/// The generated rows, in table order.
fn generated() -> Vec<Row> {
    let mut prefixes: Vec<(String, bool)> = Vec::new();
    for bind in BINDS_V {
        for value in VALUES {
            prefixes.push((bind.replace('V', value), true));
        }
    }
    prefixes.extend(BINDS.iter().map(|b| ((*b).to_owned(), true)));
    for child in CHILD_V {
        for value in VALUES {
            prefixes.push((child.replace('V', value), false));
        }
    }
    prefixes.extend(PLAIN.iter().map(|p| ((*p).to_owned(), false)));
    let mut rows = Vec::new();
    for (prefix, binds) in &prefixes {
        for (write, tilde) in WRITES {
            let family = if *binds { "bind" } else { "plain" };
            let n = rows
                .iter()
                .filter(|r: &&Row| r.id.starts_with(family))
                .count();
            rows.push(Row {
                id: format!("{family}-{n:04}"),
                kind: "proj".to_owned(),
                template: format!("{prefix}{write}"),
                binds: *binds,
                tilde,
            });
        }
    }
    // A binding inside a wrapped string reaches the write in that string.
    for wrap in ["bash -c '{B}{W}'", "sh -c \"{B}{W}\"", "eval '{B}{W}'"] {
        for bind in ["cd /; HOME={X}; ", "export HOME={X}; ", "unset HOME; "] {
            for (write, tilde) in [("echo x > ~/notes.md", true), ("cp /tmp/a ~/n", true)] {
                let n = rows.iter().filter(|r| r.id.starts_with("wrap")).count();
                rows.push(Row {
                    id: format!("wrap-{n:04}"),
                    kind: "proj".to_owned(),
                    template: wrap.replace("{B}", bind).replace("{W}", write),
                    binds: true,
                    tilde,
                });
            }
        }
    }
    for (n, (template, binds)) in EXTRA.iter().enumerate() {
        rows.push(Row {
            id: format!("extra-{n:04}"),
            kind: "proj".to_owned(),
            template: (*template).to_owned(),
            binds: *binds,
            tilde: true,
        });
    }
    rows
}

/// The rows of the base table, with their verdicts.
fn table() -> Vec<(String, String, String, Option<bool>)> {
    BASE.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut cols = line.splitn(4, '\t');
            let mut col = || cols.next().expect("four columns").to_owned();
            let (id, verdict, kind, template) = (col(), col(), col(), col());
            let verdict = match verdict.as_str() {
                "DENY" => Some(true),
                "ALLOW" => Some(false),
                "RECORD" => None,
                _ => panic!("bad verdict: {line}"),
            };
            (id, kind, unescape(&template), verdict)
        })
        .collect()
}

/// `s` with the table's `\n`, `\t` and `\\` escapes undone.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            other => panic!("bad escape \\{other:?} in {s}"),
        }
    }
    out
}

/// The fixture, with `{X}` a plain directory beside its home.
struct Layout {
    fx: Fixture,
    plain: PathBuf,
}

fn layout() -> Layout {
    let fx = fixture();
    let plain = fx
        .home
        .parent()
        .expect("fixture home has a parent")
        .join("plain");
    std::fs::create_dir_all(plain.join("x")).expect("mkdir x");
    std::fs::create_dir_all(plain.join("proj")).expect("mkdir proj");
    Layout { fx, plain }
}

impl Layout {
    /// Whether the guard refuses `template` run from `kind`'s directory.
    fn denies(&self, kind: &str, template: &str) -> bool {
        let command = template.replace("{X}", &self.plain.join("x").display().to_string());
        let cwd = match kind {
            "proj" => self.plain.join("proj"),
            _ => self.fx.cwd.clone(),
        };
        let mut p = payload(&self.fx, "Bash", json!({ "command": command }));
        p["cwd"] = json!(cwd.display().to_string());
        evaluate(&p, &pm_env(&self.fx), MpmConfig::default).is_some()
    }
}

/// The one `$HOME` write after a first assignment that appends.
const APPENDED_HOME: &str = "HOME+=/.trusty-mpm; echo x > \"$HOME/config.toml\""; // path-literal: allow (guard input)

/// #13068: the table matches the generated rows; no row the base guard
/// refuses is allowed; every row that binds `HOME` and writes `~` is refused;
/// and the rows that went ALLOW→DENY are exactly the base-allowed rows that
/// bind `HOME` and write `~`. The failure and `--nocapture` list each one.
#[test]
fn a_home_binding_only_refuses_tilde_writes_13068() {
    let table = table();
    let generated = generated();
    if let Ok(path) = std::env::var("TM_13068_RECORD_BASE") {
        record_base(&path, &generated, &table);
        return;
    }
    let stale: Vec<&str> = generated
        .iter()
        .zip(table.iter().map(Some).chain(std::iter::repeat(None)))
        .filter(|(row, t)| {
            t.is_none_or(|(id, kind, template, _)| {
                (id, kind, template) != (&row.id, &row.kind, &row.template)
            })
        })
        .map(|(row, _)| row.id.as_str())
        .collect();
    assert!(
        stale.is_empty() && table.len() == generated.len(),
        "the base table is stale: {} generated, {} tabled, first differing {:?}",
        generated.len(),
        table.len(),
        stale.first()
    );
    let unrecorded: Vec<&str> = table
        .iter()
        .filter(|t| t.3.is_none())
        .map(|t| t.0.as_str())
        .collect();
    assert!(
        unrecorded.is_empty(),
        "rows with no base verdict (run with TM_13068_RECORD_BASE at aa407476e5): {unrecorded:?}"
    );
    let layout = layout();
    let (mut loosened, mut wrong, mut tightened, mut missed) =
        (String::new(), String::new(), String::new(), String::new());
    let mut flips = 0;
    for (row, (_, _, _, base)) in generated.iter().zip(&table) {
        let base_denies = base.unwrap_or_default();
        let denies = layout.denies(&row.kind, &row.template);
        let line = format!("{}\t{:?}\n", row.id, row.template);
        // A write through `$HOME` itself after `HOME+=` is refused too: the
        // name starts with an inherited value.
        let appended = row.template == APPENDED_HOME;
        let expected_flip = (appended || row.binds && row.tilde) && !base_denies;
        // #13057: an append row may flip where its plain sibling was refused.
        let append_flip = append_sibling_denied(&row.template, &table);
        match (base_denies, denies) {
            (false, true) if append_flip => tightened.push_str(&line),
            (true, false) => loosened.push_str(&line),
            (false, true) if expected_flip => {
                flips += 1;
                tightened.push_str(&line);
            }
            (false, true) => wrong.push_str(&line),
            (false, false) if expected_flip => missed.push_str(&line),
            _ => {}
        }
    }
    let base_denied = table.iter().filter(|t| t.3 == Some(true)).count();
    let mut summary = String::new();
    let _ = writeln!(
        summary,
        "rows {}, base DENY {base_denied}, ALLOW->DENY {flips}",
        table.len()
    );
    println!("{summary}ALLOW->DENY rows:\n{tightened}");
    assert!(loosened.is_empty(), "DENY->ALLOW rows:\n{loosened}");
    assert!(
        wrong.is_empty(),
        "ALLOW->DENY rows outside the binding:\n{wrong}"
    );
    assert!(
        missed.is_empty(),
        "binding `~` rows still allowed:\n{missed}"
    );
}

/// Whether `template` binds `HOME` by `HOME+=` and the same row spelled
/// `HOME=$HOME…` is base-refused: `HOME+=v` is `HOME=${HOME}v` (#13057).
fn append_sibling_denied(template: &str, table: &[(String, String, String, Option<bool>)]) -> bool {
    if !template.contains("HOME+=") {
        return false;
    }
    let plain = template.replace("HOME+=", "HOME=$HOME");
    table
        .iter()
        .any(|(_, _, t, base)| *t == plain && *base == Some(true))
}

/// The record mode: write each generated row's verdict, in table form, to
/// `path`; fail if a verdict the table already records differs.
fn record_base(path: &str, generated: &[Row], table: &[(String, String, String, Option<bool>)]) {
    let escape = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('\n', "\\n")
            .replace('\t', "\\t")
    };
    let layout = layout();
    let (mut out, mut differs) = (String::new(), String::new());
    for row in generated {
        let denies = layout.denies(&row.kind, &row.template);
        let verdict = if denies { "DENY" } else { "ALLOW" };
        let _ = writeln!(
            out,
            "{}\t{verdict}\t{}\t{}",
            row.id,
            row.kind,
            escape(&row.template)
        );
        let tabled = table.iter().find(|t| t.0 == row.id).and_then(|t| t.3);
        if tabled.is_some_and(|t| t != denies) {
            let _ = writeln!(differs, "{}\t{verdict}\t{:?}", row.id, row.template);
        }
    }
    std::fs::write(path, out).expect("write the recorded base table");
    assert!(
        differs.is_empty(),
        "recorded verdicts differ from the table:\n{differs}"
    );
}
