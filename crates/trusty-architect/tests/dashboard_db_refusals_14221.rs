//! #14221: data that `dashboard-db.py` refuses to store, or cannot.
//!
//! A lone surrogate, an integer of more than 4,300 digits, and `NaN` in a
//! field that allows `null`. The expected values follow from reading the
//! script, its store and CPython's `json` and UTF-8 codec; they are not a
//! recording. A traceback (exit 1) cannot be recorded.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use trusty_architect::FakeClock;
use trusty_architect::dashboard::pydb::{Kick, Options, run_os};

const NULLABLE: &str = r#"{"type": "object", "properties": {"note": {"type": ["string", "null"]}, "n": {"type": ["number", "null"]}}}"#;
const DIGITS: &str = "dashboard-db: invalid_argument: invalid JSON: Exceeds the limit (4300 digits) for integer string conversion: value has 4301 digits; use sys.set_int_max_str_digits() to increase the limit\n";

struct Store {
    tmp: tempfile::TempDir,
    fmt: &'static str,
    schema: &'static str,
}

impl Store {
    /// A store with one item, question, goal and note; the writes that made
    /// them also made the lock file and its claims.
    fn new(fmt: &'static str, schema: &'static str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let schemas = tmp.path().join("schemas/dashboard");
        std::fs::create_dir_all(&schemas).unwrap();
        for name in ["items", "questions", "goals"] {
            std::fs::write(schemas.join(format!("{name}.schema.json")), NULLABLE).unwrap();
        }
        let mut st = Self {
            tmp,
            fmt,
            schema: "off",
        };
        st.accepts(&["set", "items", "B01", "--allow-id", "--json", &item("1")]);
        for (coll, id) in [("questions", "Q01"), ("goals", "G01"), ("notes", "n1")] {
            st.accepts(&["set", coll, id, "--allow-id", "--json", r#"{"v": 1}"#]);
        }
        st.schema = schema;
        st
    }

    fn go(&self, args: &[&str]) -> (i32, String, String) {
        self.go_os(args.iter().map(OsString::from).collect())
    }

    /// Runs the command line: exit code, stdout, stderr.
    fn go_os(&self, args: Vec<OsString>) -> (i32, String, String) {
        let root = self.tmp.path();
        let env = |k: &str| match k {
            "DASHBOARD_FORMAT" => Some(self.fmt.to_owned()),
            "DASHBOARD_SCHEMA" => Some(self.schema.to_owned()),
            _ => None,
        };
        let kick: Kick = Arc::new(|| Err("the kick must not run here".into()));
        let o = Options {
            checkout: root.to_path_buf(),
            cwd: root.to_path_buf(),
            env: &env,
            clock: Arc::new(FakeClock::new(1_791_600_000.0)),
            datg: "datg".into(),
            kick,
            kick_timeout: Duration::from_secs(5),
        };
        let mut argv = vec![OsString::from("--root"), root.join("oq").into()];
        argv.extend(args);
        let out = run_os(&argv, &mut std::io::empty(), &o);
        (out.code, out.stdout, out.stderr)
    }

    /// Every file under the root, hidden ones included, with its bytes.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    let bytes = std::fs::read(&p).unwrap();
                    out.insert(p, bytes);
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(self.tmp.path(), &mut out);
        out
    }

    /// The command prints nothing, changes no file and exits `code`; its stderr.
    fn refuses(&self, args: &[&str], code: i32) -> String {
        self.refuses_os(args.iter().map(OsString::from).collect(), code)
    }

    fn refuses_os(&self, args: Vec<OsString>, code: i32) -> String {
        let shown: String = format!("{args:?}").chars().take(200).collect();
        let before = self.files();
        let (got, out, err) = self.go_os(args);
        assert_eq!((got, out.as_str()), (code, ""), "{shown}: {err}");
        assert!(self.files() == before, "a file changed: {shown}");
        err
    }

    fn accepts(&self, args: &[&str]) -> String {
        let (code, out, err) = self.go(args);
        assert_eq!(code, 0, "{out}{err}");
        out
    }

    /// Puts a document into the store as another program would.
    fn plant(&self, coll: &str, id: &str, data: &str) {
        let oq = self.tmp.path().join("oq");
        if self.fmt == "dir" {
            let body = format!(r#"{{"version": 1, {}"#, &data[1..]);
            std::fs::write(oq.join(coll).join(format!("{id}.json")), body).unwrap();
        } else {
            let path = oq.join(format!("{coll}.jsonl"));
            let mut text = std::fs::read_to_string(&path).unwrap();
            text += &format!("{{\"data\":{data},\"id\":\"{id}\",\"sv\":1,\"version\":1}}\n");
            std::fs::write(path, text).unwrap();
        }
    }
}

/// A blocker whose field `v` is the JSON text `v`.
fn item(v: &str) -> String {
    format!(
        r#"{{"kind": "blocker", "status": "open", "title": "x", "summary": "Sample", "v": {v}}}"#
    )
}

/// One command line per write command that takes JSON, each storing the JSON text `v`.
fn writes(v: &str) -> Vec<Vec<String>> {
    let note = format!(r#"{{"v": {v}}}"#);
    let op = |kind: &str, id: &str, data: &str| {
        format!(r#"{{"op": "{kind}", "collection": "notes", "id": "{id}", "data": {data}}}"#)
    };
    let good = op("set", "n8", r#"{"v": 1}"#);
    let (set, update) = (op("set", "n9", &note), op("update", "n1", &note));
    let list = format!("[{good}, {set}]");
    let ops = format!(r#"{{"ops": [{update}, {good}]}}"#);
    let row = item(v);
    let all: [&[&str]; 8] = [
        &["create", "items", "B", "--json", &row],
        &["set", "items", "B09", "--allow-id", "--json", &row],
        &["update", "items", "B01", "--json", &row],
        &["create", "notes", "N", "--json", &note],
        &["set", "notes", "n9", "--json", &note],
        &["update", "notes", "n1", "--json", &note],
        &["batch", &list],
        &["batch", &ops],
    ];
    all.iter()
        .map(|a| a.iter().map(|x| (*x).to_owned()).collect())
        .collect()
}

fn strs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// Checks the refusal of a text that Python cannot encode.
fn unencodable(st: &Store, args: Vec<OsString>) {
    let (code, start) = if st.fmt == "dir" {
        (
            1,
            "UnicodeEncodeError: 'utf-8' codec can't encode character",
        )
    } else {
        (2, "dashboard-db: invalid_argument: ")
    };
    let err = st.refuses_os(args, code);
    assert!(err.starts_with(start), "{err}");
    assert!(err.ends_with(": surrogates not allowed\n"), "{err}");
}

#[test]
fn every_write_command_refuses_a_lone_surrogate() {
    for fmt in ["dir", "jsonl"] {
        let st = Store::new(fmt, "off");
        for v in [
            r#""ok \ud83d""#,
            r#""\ude00 ok""#,
            r#"{"\ud83d": 1}"#,
            r#"[{"a": ["\ud83d\ud83d"]}]"#,
        ] {
            for args in writes(v) {
                unencodable(&st, os(&strs(&args)));
            }
        }
    }
    let args = ["set", "notes", "n9", "--json", r#"{"t": "ok \ud83d"}"#];
    assert_eq!(
        Store::new("dir", "off").refuses(&args, 1),
        "UnicodeEncodeError: 'utf-8' codec can't encode character '\\ud83d' in position 13: surrogates not allowed\n"
    );
    assert_eq!(
        Store::new("jsonl", "off").refuses(&args, 2),
        "dashboard-db: invalid_argument: notes: n9: not valid UTF-8: 'utf-8' codec can't encode character '\\ud83d' in position 17: surrogates not allowed\n"
    );
}

#[test]
fn every_write_command_accepts_a_surrogate_pair() {
    for fmt in ["dir", "jsonl"] {
        for (v, stored) in [
            (r#""ok \ud83d\ude00""#, "ok \u{1f600}"),
            (r#""ok \ufffd""#, "ok \u{fffd}"),
            ("\"ok \u{10d83d}\"", "ok \u{10d83d}"),
        ] {
            for args in writes(v) {
                let st = Store::new(fmt, "off");
                st.accepts(&strs(&args));
                let hit = st
                    .files()
                    .values()
                    .any(|b| String::from_utf8_lossy(b).contains(stored));
                assert!(hit, "{fmt} {args:?}");
            }
        }
    }
}

/// Python reads such a byte of the command line as a lone surrogate.
#[test]
fn an_argument_that_is_not_utf8_is_refused_by_the_write_commands() {
    let with = |args: &[&str]| {
        let mut all = os(args);
        all.push(OsString::from_vec(b"ok \xff".to_vec()));
        all
    };
    for fmt in ["dir", "jsonl"] {
        let st = Store::new(fmt, "off");
        unencodable(&st, with(&["log", "items", "B01"]));
        unencodable(&st, with(&["status-brief", "B01", "b1"]));
        st.accepts(&["log", "items", "B01", "ok \u{1f600}"]);
        st.accepts(&["status-brief", "B01", "b1", "ok \u{1f600}"]);
        // A reader takes the byte lossily, as before.
        let (code, out, _) = st.go_os(with(&["list", "notes", "--status"]));
        assert_eq!((code, out.as_str()), (0, "[]\n"));
    }
}

#[test]
fn a_stored_lone_surrogate_is_read_as_before_and_stops_a_write_that_keeps_it() {
    for fmt in ["dir", "jsonl"] {
        let st = Store::new(fmt, "off");
        st.plant("notes", "n5", r#"{"a": "old \ud83d", "b": 1}"#);
        assert!(st.accepts(&["get", "notes", "n5"]).contains("old \u{fffd}"));
        unencodable(&st, os(&["update", "notes", "n5", "--json", r#"{"b": 2}"#]));
        if fmt == "jsonl" {
            // The whole collection is one file.
            unencodable(&st, os(&["set", "notes", "n9", "--json", r#"{"b": 2}"#]));
        }
        // The prune log cannot hold the document, so it is not deleted.
        st.refuses(&["delete", "notes", "n5"], 1);
        st.accepts(&["update", "notes", "n5", "--json", r#"{"a": "new"}"#]);
        st.accepts(&["delete", "notes", "n5"]);

        let old = r#"{"kind": "blocker", "log": [{"text": "old \ud83d"}]}"#;
        st.plant("items", "B05", old);
        unencodable(&st, os(&["log", "items", "B05", "new"]));
    }
}

#[test]
fn every_write_command_refuses_an_integer_past_4300_digits() {
    let max = "9".repeat(4300);
    for fmt in ["dir", "jsonl"] {
        let st = Store::new(fmt, "off");
        for v in [format!("{max}9"), format!("-{max}9"), format!("[{max}9]")] {
            for args in writes(&v) {
                assert_eq!(st.refuses(&strs(&args), 2), DIGITS);
            }
        }
        for v in [
            max.clone(),
            format!("-{max}"),
            format!("0.{max}9"),
            format!("1e-{max}9"),
        ] {
            for args in writes(&v) {
                Store::new(fmt, "off").accepts(&strs(&args));
            }
        }
    }
}

#[test]
fn a_stored_integer_past_4300_digits_is_read_as_before_and_stops_an_update() {
    let long = "9".repeat(4301);
    for fmt in ["dir", "jsonl"] {
        let st = Store::new(fmt, "off");
        st.plant("notes", "n5", &format!(r#"{{"a": {long}, "b": 1}}"#));
        assert!(st.accepts(&["get", "notes", "n5"]).contains(&long));
        let err = st.refuses(&["update", "notes", "n5", "--json", r#"{"b": 2}"#], 2);
        assert!(err.contains(": Exceeds the limit (4300 digits)"), "{err}");
    }
}

/// `create`, `set`, `update` and `batch` of `data`: the id each writes and its command line.
fn schema_writes(coll: &str, prefix: &str, data: &str) -> Vec<(String, Vec<String>)> {
    let (new, old) = (format!("{prefix}02"), format!("{prefix}01"));
    let op = |kind: &str, id: &str| {
        format!(r#"[{{"op": "{kind}", "collection": "{coll}", "id": "{id}", "data": {data}}}]"#)
    };
    let (set, update) = (op("set", &new), op("update", &old));
    let all: [(&str, &[&str]); 5] = [
        (&new, &["create", coll, prefix, "--json", data]),
        (&new, &["set", coll, &new, "--json", data]),
        (&old, &["update", coll, &old, "--json", data]),
        (&new, &["batch", &set]),
        (&old, &["batch", &update]),
    ];
    all.iter()
        .map(|(id, a)| {
            let args = a.iter().map(|x| (*x).to_owned()).collect();
            ((*id).to_owned(), args)
        })
        .collect()
}

#[test]
fn a_non_finite_number_is_not_null_to_the_schema() {
    for v in ["NaN", "Infinity", "-Infinity"] {
        let bad = format!(r#"{{"note": {v}}}"#);
        // `questions` writes meet the schema in both formats.
        for fmt in ["dir", "jsonl"] {
            let st = Store::new(fmt, "warn");
            for (id, args) in schema_writes("questions", "Q", &bad) {
                let err = st.refuses(&strs(&args), 2);
                let want = format!(
                    "dashboard-db: invalid_argument: questions write refused by schema: questions/{id}: /note: expected string|null, got float\n"
                );
                assert!(err.ends_with(&want), "{args:?}: {err}");
            }
        }
        // Any other collection: the jsonl format refuses, the dir format stores the value.
        let warn = Store::new("jsonl", "warn");
        let enforce = Store::new("jsonl", "enforce");
        for (id, args) in schema_writes("goals", "G", &bad) {
            let problem = format!("goals/{id}: /note: expected string|null, got float\n");
            let err = warn.refuses(&strs(&args), 2);
            assert!(err.contains(&format!("schema warning: {problem}")), "{err}");
            assert!(err.contains("not canonically encodable"), "{err}");
            let err = enforce.refuses(&strs(&args), 2);
            assert!(
                err.ends_with(&format!("schema_invalid: {problem}")),
                "{err}"
            );
            let dir = Store::new("dir", "off");
            dir.accepts(&strs(&args));
            let doc = dir.files()[&dir.tmp.path().join(format!("oq/goals/{id}.json"))].clone();
            assert!(String::from_utf8(doc).unwrap().contains(v));
        }
    }
    let st = Store::new("dir", "off");
    for ok in [r#"{"note": null}"#, r#"{"n": NaN}"#, r#"{"n": null}"#] {
        st.accepts(&["update", "questions", "Q01", "--json", ok]);
    }
}

/// `validate` only reads, so it still takes a stored `NaN` as `null`.
#[test]
fn validate_reads_a_stored_nan_as_before() {
    let st = Store::new("dir", "off");
    std::fs::remove_dir_all(st.tmp.path().join("oq/notes")).unwrap();
    st.plant("goals", "G05", r#"{"note": NaN}"#);
    let out = st.accepts(&["validate"]);
    assert!(out.contains("\"errors\": []"), "{out}");
}
