//! #14221: values `dashboard-db.py` puts in a `set`: a sub-question's `key` and a `specs` `url`.
//!
//! Python cannot hash a list or an object, so the command ends in an uncaught
//! `TypeError`: exit 1, nothing written. The expected values follow from
//! reading `normalize_subs` and `move_title_urls`; they are not a recording.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use trusty_architect::FakeClock;
use trusty_architect::dashboard::pydb::{Kick, Options, run};

/// JSON values Python cannot hash, with their type names.
const UNHASHABLE: [(&str, &str); 4] = [
    ("[]", "list"),
    (r#"["a"]"#, "list"),
    ("{}", "dict"),
    (r#"{"a": 1}"#, "dict"),
];
/// `specs` whose `url` values Python can hash, a missing one and a non-object included.
const SCALAR_SPECS: &str = r#"{"url": "https://example.com/a"}, {"url": 1}, {"url": 1.5}, {"url": true}, {"url": null}, {"label": "no url"}, "text""#;

struct Store(tempfile::TempDir);

impl Store {
    /// A store that holds the open blocker `B01`, with `extra` fields.
    fn new(extra: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let items = tmp.path().join("oq/items");
        std::fs::create_dir_all(&items).unwrap();
        let doc = format!(
            r#"{{"kind": "blocker", "status": "open", "title": "Old", "summary": "Sample"{extra}, "version": 1}}"#
        );
        std::fs::write(items.join("B01.json"), doc).unwrap();
        Self(tmp)
    }

    /// Runs the command line: exit code, stdout, stderr.
    fn go(&self, args: &[&str]) -> (i32, String, String) {
        let root = self.0.path();
        let env = |_: &str| -> Option<String> { None };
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
        let mut argv = vec!["--root".to_owned(), root.join("oq").display().to_string()];
        argv.extend(args.iter().map(|a| (*a).to_owned()));
        let out = run(&argv, &mut std::io::empty(), &o);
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
        walk(self.0.path(), &mut out);
        out
    }

    fn stored(&self, id: &str) -> serde_json::Value {
        let path = self.0.path().join(format!("oq/items/{id}.json"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// `args` ends in Python's `TypeError` for `ty` and changes no file.
    fn stops(&self, args: &[&str], ty: &str) {
        let before = self.files();
        let got = self.go(args);
        let err =
            format!("TypeError: cannot use '{ty}' as a set element (unhashable type: '{ty}')\n");
        assert_eq!(got, (1, String::new(), err), "{args:?}");
        assert_eq!(self.files(), before, "{args:?}");
    }

    fn accepts(&self, args: &[&str]) {
        let (code, out, err) = self.go(args);
        assert_eq!(code, 0, "{args:?}: {out}{err}");
    }
}

/// A blocker with one sub-question per JSON value in `keys`.
fn with_subs(keys: &[&str]) -> String {
    let subs: Vec<String> = keys
        .iter()
        .map(|k| format!(r#"{{"key": {k}, "question": "q"}}"#))
        .collect();
    format!(
        r#"{{"kind": "blocker", "status": "open", "title": "x", "summary": "Sample", "subs": [{}]}}"#,
        subs.join(", ")
    )
}

/// A blocker with `title` and the JSON list items `specs`.
fn with_specs(title: &str, specs: &str) -> String {
    format!(
        r#"{{"kind": "blocker", "status": "open", "title": "{title}", "summary": "Sample", "specs": [{specs}]}}"#
    )
}

/// A blocker whose title holds a web address and whose second spec has `url`.
fn bad_url(url: &str) -> String {
    with_specs(
        "See https://example.com/a",
        &format!(r#"{{"url": "https://example.com/b"}}, {{"url": {url}}}"#),
    )
}

fn op(kind: &str, id: &str, data: &str) -> String {
    format!(r#"{{"op": "{kind}", "collection": "items", "id": "{id}", "data": {data}}}"#)
}

#[test]
fn create_stops_on_a_sub_question_key_that_cannot_be_hashed() {
    for (key, ty) in UNHASHABLE {
        let st = Store::new("");
        for keys in [&[key][..], &["\"a\"", key][..]] {
            st.stops(&["create", "items", "B", "--json", &with_subs(keys)], ty);
        }
    }
}

/// Only `create` reads `subs`, so the other commands store such a key.
#[test]
fn set_update_and_batch_store_sub_questions_unchecked() {
    for (key, _) in UNHASHABLE {
        let body = with_subs(&[key]);
        let st = Store::new("");
        st.accepts(&["set", "items", "B02", "--allow-id", "--json", &body]);
        st.accepts(&["update", "items", "B01", "--json", &body]);
        st.accepts(&["batch", &format!("[{}]", op("set", "B03", &body))]);
        for id in ["B01", "B02", "B03"] {
            let want: serde_json::Value = serde_json::from_str(key).unwrap();
            assert_eq!(st.stored(id)["subs"][0]["key"], want, "{id}");
        }
    }
}

#[test]
fn sub_question_keys_compare_as_python_set_members() {
    let distinct = [
        "\"a\"",
        "\"1\"",
        "1",
        "2.5",
        "false",
        "null",
        "9007199254740993",
        "9007199254740992.0",
        "100000000000000000001",
        "1e20",
        "1152921504606847000",
        "1152921504606846976.0",
    ];
    let st = Store::new("");
    st.accepts(&["create", "items", "B", "--json", &with_subs(&distinct)]);
    assert_eq!(st.stored("B02")["subs"].as_array().unwrap().len(), 12);
    for (a, b, shown) in [
        ("\"a\"", "\"a\"", "'a'"),
        ("null", "null", "None"),
        ("1", "1.0", "1.0"),
        ("1", "true", "True"),
        ("0", "false", "False"),
        ("0", "-0.0", "-0.0"),
        ("100000000000000000000", "1e20", "1e+20"),
        (
            "1152921504606846976",
            "1152921504606846976.0",
            "1.152921504606847e+18",
        ),
        (
            "1152921504606846976.0",
            "1152921504606846976",
            "1152921504606846976",
        ),
        ("NaN", "NaN", "nan"),
    ] {
        let before = st.files();
        let got = st.go(&["create", "items", "B", "--json", &with_subs(&[a, b])]);
        let err = format!("dashboard-db: invalid_argument: subs[1]: duplicate key {shown}\n");
        assert_eq!(got, (2, String::new(), err), "{a} {b}");
        assert_eq!(st.files(), before, "{a} {b}");
    }
}

#[test]
fn create_stops_on_a_spec_url_that_cannot_be_hashed() {
    for (url, ty) in UNHASHABLE {
        Store::new("").stops(&["create", "items", "B", "--json", &bad_url(url)], ty);
    }
}

#[test]
fn set_stops_on_a_spec_url_that_cannot_be_hashed() {
    for (url, ty) in UNHASHABLE {
        let st = Store::new("");
        let body = bad_url(url);
        st.stops(&["set", "items", "B02", "--allow-id", "--json", &body], ty);
        st.stops(
            &["set", "items", "B01", "--if-version", "1", "--json", &body],
            ty,
        );
        // `http` in the title is enough; it need not start a URL.
        let body = with_specs("About http", &format!(r#"{{"url": {url}}}"#));
        st.stops(&["set", "items", "B02", "--allow-id", "--json", &body], ty);
    }
}

#[test]
fn update_stops_on_a_spec_url_that_cannot_be_hashed() {
    for (url, ty) in UNHASHABLE {
        Store::new("").stops(&["update", "items", "B01", "--json", &bad_url(url)], ty);
        // The stored specs are read when the update brings a title URL and no specs.
        let st = Store::new(&format!(r#", "specs": [{{"url": {url}}}]"#));
        let body = r#"{"title": "See https://example.com/a"}"#;
        st.stops(&["update", "items", "B01", "--json", body], ty);
    }
}

#[test]
fn batch_with_one_spec_url_that_cannot_be_hashed_writes_nothing() {
    for (url, ty) in UNHASHABLE {
        let st = Store::new("");
        let good = op("set", "B02", &with_specs("See https://example.com/a", ""));
        for bad in [
            op("set", "B03", &bad_url(url)),
            op("update", "B01", &bad_url(url)),
        ] {
            st.stops(&["batch", &format!("[{good}, {bad}]")], ty);
            st.stops(&["batch", &format!("[{bad}, {good}]")], ty);
        }
    }
}

#[test]
fn every_command_accepts_spec_urls_that_can_be_hashed() {
    let body = with_specs("See https://example.com/a", SCALAR_SPECS);
    let want: serde_json::Value = serde_json::from_str(&format!("[{SCALAR_SPECS}]")).unwrap();
    let st = Store::new("");
    st.accepts(&["create", "items", "B", "--json", &body]);
    st.accepts(&["set", "items", "B03", "--allow-id", "--json", &body]);
    st.accepts(&["update", "items", "B01", "--json", &body]);
    st.accepts(&["batch", &format!("[{}]", op("set", "B04", &body))]);
    for id in ["B01", "B02", "B03", "B04"] {
        let doc = st.stored(id);
        assert_eq!(doc["specs"], want, "{id}: the title URL is already listed");
        assert_eq!(doc["title"], "See example.com/a", "{id}");
    }
    // With no web address in the title the script builds no set.
    let plain = with_specs("Plain", r#"{"url": ["a"]}"#);
    st.accepts(&["set", "items", "B05", "--allow-id", "--json", &plain]);
}
