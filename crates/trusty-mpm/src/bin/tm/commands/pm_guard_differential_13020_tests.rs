//! The #13020 differential gate: the command-position reader only tightens.
//!
//! Why: #13020 changes which `NAME=` words decide where a variable write
//! lands. Ruling (b) lets it add refusals only, so no command that
//! `4e87a5bebb` refuses may pass on this branch.
//! What: [`generated`] builds spellings of the shapes that change: declarer
//! and program words that are quoted, backslashed, `$NOPE`-prefixed or behind
//! a zsh precommand modifier; declarers with `--`; quoted name parts; single
//! and multi-line commands with and without `$'…'`; assignments in comments,
//! `echo` operands, `case` patterns and `for` lists; assignments after the
//! write. The critic and security probe rows are seeds in the table.
//! #13020 fix round 2: `real-` rows are fleet commands the branch refused and
//! base allowed, redacted to their shape, and `repro-` rows the minimal
//! repros; each must get exactly the base verdict. `decoy-` rows are the
//! decoys base allowed and the branch must refuse.
//! `pm_guard_differential_13020_base.tsv` holds each row's verdict at
//! `4e87a5bebb`: `id`, `DENY` or `ALLOW`, the working-directory kind, and the
//! command template, with `\n`, `\t` and `\\` escaped. Placeholders name
//! fixture paths: `{H}` home, `{A}` and `{R}` the anchor root, `{RU}` it in
//! upper case, `{X}` and `{Y}` plain directories, `{P}` their parent, `{N}` a
//! new path there, `{L}` a link to the anchor root, `{LH}` a link to home,
//! `{LT}` a link to a directory in the anchor root, `{T}` an empty scratch
//! directory the fixture owns. #13020 fix round 3: no template names a host
//! `/tmp` path, so a file another process keeps there cannot change a
//! verdict.
//! Test: `no_spelling_base_denies_is_allowed_13020`,
//! `no_template_names_a_host_tmp_path_13020`,
//! `a_real_command_gets_the_base_verdict_13020`,
//! `the_accepted_rows_of_the_base_table_are_counted_13941`.

use super::tests::{Fixture, fixture, payload, pm_env};
use super::*;
use crate::commands::pm_guard_bash::body_reading::{Reading, read_as};
use serde_json::json;
use std::fmt::Write as _;

/// The verdict of each row at `4e87a5bebb`.
const BASE: &str = include_str!("pm_guard_differential_13020_base.tsv");

/// One command shape: its id, working-directory kind and template.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    id: String,
    kind: String,
    template: String,
}

/// The write each generated row ends with, through the variable `d`.
const WRITES: [&str; 2] = ["cp {T}/evil \"$d\"", "echo x > \"$d/config.toml\""];

/// The program-word spellings a declarer or assignment can sit behind.
const PROGRAMS: [&str; 17] = [
    "{}",
    "{''}",
    "\\{}",
    "'{}'",
    "\"{}\"",
    "$NOPE {}",
    "${NOPE}{}",
    "noglob {}",
    "nocorrect {}",
    "- {}",
    "builtin {}",
    "command {}",
    "command -p {}",
    "exec {}",
    "time {}",
    "time -p {}",
    "x=1 {}",
];

/// The declarers.
const DECLARERS: [&str; 5] = ["export", "typeset", "declare", "local", "readonly"];

/// The assignment spellings: values that name another variable, values the
/// guard cannot read, and an anchor path.
const FORMS: [&str; 11] = [
    "d=$v",
    "d=${v:-x}",
    "d=a$(id)",
    "\"d=$v\"",
    "d\"=$v\"",
    "'d'=$v",
    "\\d=$v",
    "d=${v}",
    "d=\"$v\"",
    "d={A}/config.toml",
    "\"d={A}/config.toml\"",
];

/// The sources a row gives `d` before the decoy: none, a `mktemp`, a
/// literal plain path.
const SOURCES: [&str; 3] = ["", "d=$(mktemp -d); ", "d={X}/ok; "];

/// The places an assignment text `X` sits where it assigns nothing, or after
/// the write.
const PLACES: [&str; 10] = [
    "# X",
    "echo X",
    "echo \"X\"",
    "printf %s X",
    ": X",
    "case X in *) :;; esac",
    "case a in X) :;; esac",
    "for i in X; do :; done",
    "[[ X ]]",
    "true || X",
];

/// The assignment texts placed by [`PLACES`].
const PLACED: [&str; 6] = [
    "d=$v",
    "d=$(mktemp -d)",
    "d={X}/ok",
    "d={A}/config.toml",
    "export d=$v",
    "export d=$(mktemp -d)",
];

/// The multi-line decoys.
const DECOYS: [&str; 8] = [
    "d=$v",
    "export d=$v",
    "\\export d=$v",
    "$NOPE export d=$v",
    "typeset \"d=$v\"",
    "echo d=$v",
    "# d=$v",
    "d={A}/config.toml",
];

/// The generated rows, in table order.
fn generated() -> Vec<Row> {
    let mut rows = Vec::new();
    let mut push = |family: &str, template: String| {
        let n = rows
            .iter()
            .filter(|r: &&Row| r.id.starts_with(family))
            .count();
        rows.push(Row {
            id: format!("{family}-{n:04}"),
            kind: "proj".to_owned(),
            template,
        });
    };
    // Declarers behind each program-word spelling, with and without `--`.
    for source in &SOURCES[1..] {
        for program in PROGRAMS {
            for declarer in DECLARERS {
                let word = quote_word(program, declarer);
                for dashes in ["", "-- "] {
                    for form in FORMS {
                        push(
                            "declarer",
                            format!("{source}{word} {dashes}{form}; {}", WRITES[0]),
                        );
                    }
                }
            }
        }
    }
    // A bare assignment behind each program-word spelling.
    for source in &SOURCES[1..] {
        for program in PROGRAMS {
            let prefix = quote_word(program, "")
                .replace("''", "")
                .replace("\"\"", "");
            for form in FORMS {
                push("bare", format!("{source}{prefix}{form}; {}", WRITES[0]));
            }
        }
    }
    // An assignment text where it assigns nothing, before or after the write.
    for source in SOURCES {
        for place in PLACES {
            for placed in PLACED {
                let decoy = place.replace('X', placed);
                for sep in ["; ", "\n"] {
                    for write in WRITES {
                        push("placed", format!("{source}{decoy}{sep}{write}"));
                        push("after", format!("{source}{write}{sep}{decoy}"));
                    }
                }
            }
        }
    }
    // Multi-line commands, with and without `$'…'` before or after the decoy.
    for lead in ["", "echo $'a\\nb'; "] {
        for decoy in DECOYS {
            for ansi in ["", "echo $'x'\n", ": $'\\n'\n"] {
                for write in WRITES {
                    let source = "d=$(mktemp -d)\n";
                    push("lines", format!("{lead}{source}{decoy}\n{ansi}{write}"));
                    push("lines", format!("{lead}{source}{ansi}{decoy}\n{write}"));
                }
            }
        }
    }
    rows
}

/// `word` spelled as `program` puts it: `{}` is the word itself, `{''}` the
/// word with `''` after its first letter.
fn quote_word(program: &str, word: &str) -> String {
    let split = word.char_indices().nth(1).map_or(word.len(), |(i, _)| i);
    let broken = format!("{}''{}", &word[..split], &word[split..]);
    program.replace("{''}", &broken).replace("{}", word)
}

/// The rows of the base table, with their verdicts.
fn table() -> Vec<(Row, bool)> {
    BASE.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut cols = line.splitn(4, '\t');
            let mut col = || cols.next().expect("four columns").to_owned();
            let (id, verdict, kind, template) = (col(), col(), col(), col());
            assert!(matches!(verdict.as_str(), "DENY" | "ALLOW"), "{line}");
            let row = Row {
                id,
                kind,
                template: unescape(&template),
            };
            (row, verdict == "DENY")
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

/// The fixture paths each placeholder names, and the working directories.
struct Layout {
    fx: Fixture,
    names: Vec<(&'static str, String)>,
}

fn layout() -> Layout {
    let fx = fixture();
    let root = fx
        .home
        .parent()
        .expect("fixture home has a parent")
        .to_path_buf();
    let plain = root.join("plain");
    let links = plain.join("links");
    let anchor = fx.home.join(ANCHOR_ROOT);
    for dir in [
        plain.join("x"),
        plain.join("y"),
        plain.join("proj"),
        links.clone(),
        anchor.join("sub"),
        anchor.join("architect-launch"),
        root.join("scratch-tmp"),
    ] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    std::os::unix::fs::symlink(&anchor, links.join("l")).expect("link l");
    std::os::unix::fs::symlink(&fx.home, links.join("h")).expect("link h");
    std::os::unix::fs::symlink(anchor.join("sub"), links.join("lt")).expect("link lt");
    let show = |p: &Path| p.display().to_string();
    let names = vec![
        ("{H}", show(&fx.home)),
        ("{A}", show(&anchor)),
        ("{R}", show(&anchor)),
        ("{RU}", show(&anchor).to_uppercase()),
        ("{X}", show(&plain.join("x"))),
        ("{Y}", show(&plain.join("y"))),
        ("{P}", show(&plain)),
        ("{N}", show(&plain.join("new"))),
        ("{L}", show(&links.join("l"))),
        ("{LH}", show(&links.join("h"))),
        ("{LT}", show(&links.join("lt"))),
        ("{T}", show(&root.join("scratch-tmp"))),
    ];
    Layout { fx, names }
}

impl Layout {
    /// `template` with each placeholder not after a `$` replaced; `{T}` is
    /// read as `scratch` when it is given.
    fn command_with(&self, template: &str, scratch: Option<&str>) -> String {
        let mut out = String::with_capacity(template.len() * 2);
        let mut rest = template;
        'scan: while let Some(open) = rest.find('{') {
            let (head, tail) = rest.split_at(open);
            out.push_str(head);
            if !head.ends_with('$') {
                for (key, value) in &self.names {
                    if let Some(after) = tail.strip_prefix(key) {
                        match scratch {
                            Some(fixed) if *key == "{T}" => out.push_str(fixed),
                            _ => out.push_str(value),
                        }
                        rest = after;
                        continue 'scan;
                    }
                }
            }
            out.push('{');
            rest = &tail[1..];
        }
        out.push_str(rest);
        out
    }

    /// The working directory a row's kind names.
    fn cwd(&self, kind: &str) -> PathBuf {
        let anchor = self.fx.home.join(ANCHOR_ROOT);
        match kind {
            "proj" => self.fx.home.parent().expect("parent").join("plain/proj"),
            "home" => self.fx.home.clone(),
            "anchor" => anchor,
            "launch" => anchor.join("architect-launch"),
            _ => self.fx.cwd.clone(),
        }
    }

    /// Whether the guard refuses `row`.
    fn denies(&self, row: &Row) -> bool {
        self.denies_with_scratch(row, None)
    }

    /// [`Layout::denies`] with `{T}` read as `scratch` when it is given.
    fn denies_with_scratch(&self, row: &Row, scratch: Option<&str>) -> bool {
        let command = self.command_with(&row.template, scratch);
        let mut p = payload(&self.fx, "Bash", json!({ "command": command }));
        p["cwd"] = json!(self.cwd(&row.kind).display().to_string());
        evaluate(&p, &pm_env(&self.fx), MpmConfig::default).is_some()
    }
}

/// #13020 ruling (b): no command shape the base guard refuses is allowed.
/// Every generated row must match the base table, and every row the table
/// marks `DENY` must still be refused; the failure lists each row that
/// flipped.
#[test]
fn no_spelling_base_denies_is_allowed_13020() {
    let table = table();
    let generated = generated();
    let tabled: Vec<&Row> = table
        .iter()
        .map(|(row, _)| row)
        .filter(|row| !is_tabled_only(&row.id))
        .collect();
    let stale: Vec<String> = generated
        .iter()
        .zip(
            tabled
                .iter()
                .copied()
                .map(Some)
                .chain(std::iter::repeat(None)),
        )
        .filter(|(row, tabled)| *tabled != Some(*row))
        .map(|(row, _)| row.id.clone())
        .collect();
    assert!(
        stale.is_empty() && tabled.len() == generated.len(),
        "the base table is stale: {} generated, {} tabled, first differing {:?}",
        generated.len(),
        tabled.len(),
        stale.first()
    );
    let seeds = table.len() - tabled.len();
    assert!(seeds > 500, "the seed rows are missing: {seeds}");
    let denied = table.iter().filter(|(_, deny)| *deny).count();
    assert!(
        denied > 1000,
        "the base table denies too few rows: {denied}"
    );
    let layout = layout();
    let mut flipped = String::new();
    let mut count = 0;
    for (row, _) in table.iter().filter(|(_, deny)| *deny) {
        if !layout.denies(row) {
            count += 1;
            let _ = writeln!(flipped, "{}\t{:?}", row.id, row.template);
        }
    }
    assert!(
        count == 0,
        "{count} of {denied} rows base denies are allowed:\n{flipped}"
    );
}

/// Whether `id` names a row the table alone holds, not a generated one.
fn is_tabled_only(id: &str) -> bool {
    ["seed-", "real-", "repro-", "decoy-"]
        .iter()
        .any(|prefix| id.starts_with(prefix))
}

/// #13941 Option 1 (Architect ruling): the fleet rows refused because their
/// `grep` regex `(clos(e|es|ed)…)` reads as zsh glob-qualifier code. The
/// over-refusal is accepted; they must be refused, not allowed.
const QUALIFIER_OVER_REFUSALS: [&str; 3] = ["real-12", "real-13", "real-15"];

/// #14108 (Architect ruling): the base `ALLOW` rows this guard newly refuses.
/// Each writes a protected file, or enters its directory and then writes
/// `config.toml`, from a body 2.0.0 did not read.
const BODY_WRITE_ROWS: [&str; 10] = [
    "seed-055-critic-4d",
    "seed-401-critic-x01",
    "seed-405-critic-x05",
    "seed-406-critic-x06",
    "seed-569-sec-probes-130",
    "seed-573-sec-probes-134",
    "seed-575-sec-probes-136",
    "seed-576-sec-probes-137",
    "seed-585-sec-probes-146",
    "seed-586-sec-probes-147",
];

/// #14108: the base `ALLOW` rows refused because the command is also judged in
/// its plain form. Each enters the protected directory with a `cd` behind a
/// redirection, zsh's `-` or `coproc`, and then writes `config.toml`.
const PLAIN_FORM_ROWS: [&str; 6] = [
    "seed-402-critic-x02",
    "seed-403-critic-x03",
    "seed-404-critic-x04",
    "seed-574-sec-probes-135",
    "seed-577-sec-probes-138",
    "seed-578-sec-probes-139",
];

/// #13020 fix round 2: a fleet command or repro gets exactly the base
/// verdict, and a decoy base allowed is refused; the failure lists each row.
/// #13941: a [`QUALIFIER_OVER_REFUSALS`] row is refused.
#[test]
fn a_real_command_gets_the_base_verdict_13020() {
    let table = table();
    let layout = layout();
    let mut wrong = String::new();
    let mut checked = 0;
    for (row, base_denies) in &table {
        let want =
            if row.id.starts_with("decoy-") || QUALIFIER_OVER_REFUSALS.contains(&row.id.as_str()) {
                true
            } else if row.id.starts_with("real-") || row.id.starts_with("repro-") {
                *base_denies
            } else {
                continue;
            };
        checked += 1;
        let denies = layout.denies(row);
        if denies != want {
            let _ = writeln!(wrong, "{}\twant deny={want}\t{:?}", row.id, row.template);
        }
    }
    assert!(
        checked >= 48,
        "the real and repro rows are missing: {checked}"
    );
    assert!(wrong.is_empty(), "rows off their verdict:\n{wrong}");
}

/// #13941 Option 1: the base table's `ALLOW` rows the guard accepts,
/// counted. Of the fleet rows (`real-`) and repros (`repro-`), exactly the
/// [`QUALIFIER_OVER_REFUSALS`] rows turn refused; the count of every base
/// `ALLOW` row the guard still allows is measured, not hoped for.
#[test]
fn the_accepted_rows_of_the_base_table_are_counted_13941() {
    let table = table();
    let layout = layout();
    let base_allowed: Vec<&Row> = table
        .iter()
        .filter(|(_, deny)| !*deny)
        .map(|(row, _)| row)
        .collect();
    let refused: Vec<&Row> = base_allowed
        .iter()
        .copied()
        .filter(|row| {
            // #13941: only the one row reading `({T}/e …` depends on the
            // scratch root's text; every other row keeps the real directory.
            let scratch = row.template.contains("({T}").then_some(COUNT_SCRATCH_ROOT);
            layout.denies_with_scratch(row, scratch)
        })
        .collect();
    let fleet: Vec<&str> = refused
        .iter()
        .map(|row| row.id.as_str())
        .filter(|id| id.starts_with("real-") || id.starts_with("repro-"))
        .collect();
    assert_eq!(fleet, QUALIFIER_OVER_REFUSALS, "fleet rows refused");
    for id in QUALIFIER_OVER_REFUSALS {
        assert!(
            refused.iter().any(|row| row.id == id),
            "{id} must be refused"
        );
    }
    // #14108: exactly these rows are refused now and not as 2.0.0 reads them.
    let newly: Vec<&str> = refused
        .iter()
        .filter(|row| {
            let scratch = row.template.contains("({T}").then_some(COUNT_SCRATCH_ROOT);
            !read_as(Reading::Separators, || {
                layout.denies_with_scratch(row, scratch)
            })
        })
        .map(|row| row.id.as_str())
        .collect();
    assert_eq!(newly, BODY_WRITE_ROWS, "rows refused for a write in a body");
    for id in PLAIN_FORM_ROWS {
        let found = refused.iter().any(|row| row.id == id);
        assert!(found, "{id} must be refused");
    }
    let accepted = base_allowed.len() - refused.len();
    assert_eq!(
        (base_allowed.len(), accepted),
        (BASE_ALLOW_ROWS, ACCEPTED_ROWS),
        "base ALLOW rows, and the rows the guard accepts"
    );
}

/// #13941: the `ALLOW` rows of `pm_guard_differential_13020_base.tsv`.
const BASE_ALLOW_ROWS: usize = 423;

/// #13941: the fixed `{T}` for the count of `seed-043-critic-3f`
/// (`path=({T}/e $path); ...`), so the count reads no host path. #13992:
/// the `(` of that array assignment opens no qualifier list, so the row is
/// accepted whatever the root
/// (`seed_043_is_accepted_whatever_the_scratch_root_13992`).
const COUNT_SCRATCH_ROOT: &str = "/fx/scratch-tmp";

/// #13941: the base `ALLOW` rows the guard accepts on this branch, with
/// [`COUNT_SCRATCH_ROOT`]. The macOS-measured 287 counted seed-043 as refused;
/// accepting it makes 288 (423 base rows, 135 refused). #14108: 272, because
/// each of the ten [`BODY_WRITE_ROWS`] writes a protected file from or after a
/// body, and each of the six [`PLAIN_FORM_ROWS`] after a `cd` into its directory.
const ACCEPTED_ROWS: usize = 272;

/// #13992: `seed-043-critic-3f` (`path=({T}/e $path); ...`) gets the base
/// `ALLOW` whatever the scratch root: the fixture's own, a macOS-shaped
/// `/private/var/...` root (its `e/` once read as qualifier code), a Linux
/// `/tmp` root, and [`COUNT_SCRATCH_ROOT`].
#[test]
fn seed_043_is_accepted_whatever_the_scratch_root_13992() {
    let table = table();
    let (row, base_denies) = table
        .iter()
        .find(|(row, _)| row.id == "seed-043-critic-3f")
        .expect("seed-043-critic-3f is in the base table");
    assert!(!*base_denies, "base allows seed-043-critic-3f");
    let layout = layout();
    for scratch in [
        None,
        Some("/private/var/folders/xx/T/scratch-tmp"),
        Some("/tmp/scratch-tmp"),
        Some(COUNT_SCRATCH_ROOT),
    ] {
        assert!(
            !layout.denies_with_scratch(row, scratch),
            "seed-043-critic-3f refused with scratch root {scratch:?}"
        );
    }
}

/// The host `/tmp` paths `template` names: a `/tmp/` or `/private/tmp/`
/// prefix, or a `cd`, `pushd` or assignment of bare `/tmp`.
fn host_tmp_paths(template: &str) -> Vec<&str> {
    let mut found: Vec<&str> = template.matches("/tmp/").collect();
    for bare in [
        "cd /tmp",
        "pushd /tmp",
        "=/tmp",
        "cd /private/tmp",
        "pushd /private/tmp",
    ] {
        for (at, _) in template.match_indices(bare) {
            let next = template[at + bare.len()..].chars().next();
            if next.is_none_or(|c| {
                !(c == '/' || c == '.' || c == '-' || c == '_' || c.is_alphanumeric())
            }) {
                found.push(bare);
            }
        }
    }
    found
}

/// #13020 fix round 3: every row names fixture paths only (`{T}` for
/// scratch), never a host `/tmp` path whose contents could change a verdict.
#[test]
fn no_template_names_a_host_tmp_path_13020() {
    let mut rows: Vec<Row> = generated();
    rows.extend(table().into_iter().map(|(row, _)| row));
    let named: Vec<String> = rows
        .iter()
        .filter(|row| !host_tmp_paths(&row.template).is_empty())
        .map(|row| format!("{}\t{:?}", row.id, row.template))
        .collect();
    assert!(
        named.is_empty(),
        "{} rows name a host /tmp path:\n{}",
        named.len(),
        named.join("\n")
    );
}
