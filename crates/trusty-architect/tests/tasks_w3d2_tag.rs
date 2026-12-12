//! Parity of the `task_tag.py` remainder with the frozen script (#12293).
//!
//! Expected values were printed by Python 3 running the Architect's script
//! on synthetic inputs: `tests/fixtures/tasks_w3d2/gen_tag.py`.

use std::path::Path;

use trusty_architect::il::json::Json;
use trusty_architect::tasks::track::shadow::ShadowRoot;
use trusty_architect::tasks::track::tag_mode::{mode_in, read_mode};
use trusty_architect::tasks::track::tag_pulse::{Parsed, Pulse, has_task, parse_pulse, strip_tags};
use trusty_architect::tasks::track::tag_relay::{Relay, main, mode_verb, relay_check};

fn fixture() -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tasks_w3d2/tag.json");
    Json::parse(&std::fs::read_to_string(p).expect("fixture")).expect("fixture json")
}

fn opt(v: &Option<String>) -> Json {
    v.as_ref().map_or(Json::Null, |s| s.as_str().into())
}

fn pulse_json(p: &Pulse) -> Json {
    Json::Obj(vec![
        ("kind".into(), p.kind.into()),
        ("id".into(), p.id.as_str().into()),
        ("stamp".into(), opt(&p.stamp)),
        ("done".into(), opt(&p.done)),
        ("est".into(), opt(&p.est)),
        ("remaining".into(), opt(&p.remaining)),
        ("pct".into(), p.pct.map_or(Json::Null, Json::Int)),
        ("line".into(), p.line.as_str().into()),
    ])
}

#[test]
fn tag_pulse_matches_python() {
    let f = fixture();
    for c in f.arr("pulse") {
        let c = c.as_arr().expect("case");
        let text = c[0].as_str().expect("text");
        let (kind, tag) = match parse_pulse(text) {
            Parsed::None => ("none", Json::Null),
            Parsed::Reject(r) => ("reject", r.into()),
            Parsed::Ok(p) => ("ok", pulse_json(&p)),
        };
        assert_eq!(Json::from(kind), c[1], "{text:?}");
        assert_eq!(tag, c[2], "{text:?}");
    }
    for c in f.arr("loose") {
        let c = c.as_arr().expect("case");
        let text = c[0].as_str().expect("text");
        assert_eq!(Json::Bool(has_task(text)), c[1], "{text:?}");
    }
    for c in f.arr("strip") {
        let c = c.as_arr().expect("case");
        let text = c[0].as_str().expect("text");
        assert_eq!(Json::Str(strip_tags(text)), c[1], "{text:?}");
    }
}

#[test]
fn tag_relay_matches_python() {
    let f = fixture();
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    for c in f.arr("relay") {
        let c = c.as_arr().expect("case");
        let r = c[1].as_arr().expect("relay");
        let relay = Relay {
            text: r[0].as_str().expect("text"),
            kind: r[1].as_str().expect("kind"),
            urgent: r[2] == Json::Bool(true),
            no_task: r[3] == Json::Bool(true),
            session: r[4].as_str().expect("session"),
            // #12897: the optional sixth field is `--owner`.
            from_owner: r.get(5) == Some(&Json::Bool(true)),
        };
        let got = relay_check(
            &relay,
            c[0].as_str().expect("mode"),
            &shadow,
            1_795_176_000.0,
        );
        assert_eq!(got.log_error, None);
        let want = c[2].as_arr().expect("want");
        assert_eq!(Json::Int(i64::from(got.code)), want[0], "{r:?}");
        assert_eq!(Json::Str(got.msg), want[1], "{r:?}");
    }
    let log = std::fs::read_to_string(shadow.task_compliance()).expect("log");
    let lines: Vec<String> = log
        .lines()
        .map(|l| l.replace("\"ts\": \"2026-11-20T12:00:00Z\"", "\"ts\": \"<TS>\""))
        .collect();
    let want: Vec<String> = f
        .arr("log")
        .iter()
        .map(|l| l.as_str().expect("l").to_owned())
        .collect();
    assert_eq!(lines, want);
    let checkout = tmp.path();
    let args = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let no_env = |_: &str| -> Option<String> { None };
    assert_eq!(
        main(
            &args(&["has-tag", "Task: T93"]),
            &no_env,
            checkout,
            &shadow,
            0.0
        )
        .1,
        0
    );
    assert_eq!(
        main(&args(&["has-tag", "none"]), &no_env, checkout, &shadow, 0.0).1,
        1
    );
    assert_eq!(
        main(&args(&["bogus"]), &no_env, checkout, &shadow, 0.0).1,
        2
    );
    let names: Vec<String> = std::fs::read_dir(tmp.path())
        .expect("read")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["shadow".to_owned()],
        "writes only under shadow/"
    );
}

#[test]
fn tag_relay_log_failure_is_reported() {
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    // A file where the trial store's directory goes: the append fails.
    std::fs::write(shadow.dir(), "").expect("blocker");
    let relay = Relay {
        text: "go",
        kind: "task-assign",
        ..Relay::default()
    };
    let got = relay_check(&relay, "refuse", &shadow, 0.0);
    assert_eq!(got.code, 1, "the verdict does not depend on the log");
    assert!(
        got.log_error.is_some(),
        "the script dropped the line silently"
    );
}

/// A scratch home whose tm config.toml holds `body`, if given.
fn home_with(body: Option<&str>) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tmp");
    if let Some(body) = body {
        let dir = tmp.path().join(".trusty-mpm");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("config.toml"), body).expect("config");
    }
    tmp
}

/// An environment with `HOME` at `home` and the extra pairs.
fn env_at(home: &Path, extra: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let mut pairs: Vec<(String, String)> = extra
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    pairs.push(("HOME".to_owned(), home.to_string_lossy().into_owned()));
    move |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
}

/// The removed-setting line for `name`.
fn removed(name: &str) -> String {
    format!("task_tag: {name} is removed and ignored; set [pm] task_ref_mode in tm's config.toml")
}

const RELAY_MSG: &str =
    "relay has no 'Task: <id>' token (task-assign relays carry one; --no-task to override)";

/// #12897: one config.toml, one mode on every surface: `(file, mode, fault
/// named)`. The same rows run in trusty-mpm `core::task_ref` (daemon and PM
/// hook) and in `python/trusty-architect/tests/test_task_tag.py` (relay.sh).
/// #12968: the last four rows are values that span lines, a BOM, and an
/// unclosed value. #13308: a row the default decides (no key, or a fault)
/// is `refuse`; an explicit `warn` is checked in
/// `read_mode_names_each_removed_setting`.
const MODE_CASES: [(Option<&str>, &str, bool); 15] = [
    (Some("[pm]\ntask_ref_mode = \"refuse\"\n"), "refuse", false),
    (Some("pm.task_ref_mode = \"refuse\"\n"), "refuse", false),
    (
        Some("pm = { task_ref_mode = \"refuse\" }\n"),
        "refuse",
        false,
    ),
    (
        Some("[pm]\ntask_ref_mode = \"refuse\"\n[other]\nbroken = \n"),
        "refuse",
        false,
    ),
    (
        Some("[pm]\ntask_ref_mode = \"refuse\"\n[pm]\nx = 1\n"),
        "refuse",
        true,
    ),
    (None, "refuse", false),
    (Some("[pm]\nx = 1\n"), "refuse", false),
    (Some("[pm]\ntask_ref_mode = \"Refuse\"\n"), "refuse", true),
    (
        Some("[tool]\npm.task_ref_mode = \"refuse\"\n"),
        "refuse",
        false,
    ),
    (Some("[pm\ntask_ref_mode = \"refuse\"\n"), "refuse", true),
    (
        Some("[pm]\ntask_ref_mode = \"refuse\"\ntask_ref_mode = \"warn\"\n"),
        "refuse",
        true,
    ),
    (
        Some("[pm]\nl = [\n  [1, 2],\n  \"a]\",\n]\ntask_ref_mode = \"refuse\"\n"),
        "refuse",
        false,
    ),
    (
        Some("[tool]\ndoc = \"\"\"\n[pm]\nx = 1\n\"\"\"\n[pm]\ntask_ref_mode = \"refuse\"\n"),
        "refuse",
        false,
    ),
    (
        Some("\u{feff}[pm]\ntask_ref_mode = \"refuse\"\n"),
        "refuse",
        false,
    ),
    (
        Some("[pm]\ndoc = \"\"\"\ntask_ref_mode = \"refuse\"\n"),
        "refuse",
        true,
    ),
];

// #12897: the relay path resolves every row as the daemon does.
#[test]
fn read_mode_agrees_with_the_daemon_on_every_form() {
    let checkout = tempfile::tempdir().expect("checkout");
    for (file, mode, fault) in MODE_CASES {
        let home = home_with(file);
        let read = read_mode(&env_at(home.path(), &[]), checkout.path());
        assert_eq!(
            (read.mode, !read.notes.is_empty()),
            (mode, fault),
            "{file:?}"
        );
    }
}

// #12897: only `task_ref_mode` inside a `[pm]` table decides.
#[test]
fn mode_in_reads_the_pm_key_only() {
    let cases: [(&str, Option<&str>); 8] = [
        ("", None),
        ("[pm]\ntask_ref_mode = \"refuse\"\n", Some("refuse")),
        ("[ pm ]  # tm\n  task_ref_mode='warn' # n\n", Some("warn")),
        ("task_ref_mode = \"refuse\"\n[pm]\nx = 1\n", None),
        ("[pm]\n[pm.sub]\ntask_ref_mode = \"refuse\"\n", None),
        ("[[pm]]\ntask_ref_mode = \"refuse\"\n", None),
        (
            "# c\n[a]\nb = 1\n[pm]\r\ntask_ref_mode = 'refuse'\r\n",
            Some("refuse"),
        ),
        ("[pm]\n# task_ref_mode = \"refuse\"\n", None),
    ];
    for (text, want) in cases {
        assert_eq!(mode_in(text), Ok(want), "{text:?}");
    }
}

// #12968: lines inside a multi-line array or string are value text, never headers.
#[test]
fn mode_in_follows_values_that_span_lines() {
    let arr = "[pm]\nl = [\n  [1, 2],\n]\ntask_ref_mode = \"refuse\"\n";
    assert_eq!(mode_in(arr), Ok(Some("refuse")));
    let lit = "[pm]\nd = \'\'\'\n[x]\n\'\'\'\ntask_ref_mode = \"refuse\"\n";
    assert_eq!(mode_in(lit), Ok(Some("refuse")));
    let hidden = "[pm]\nd = \"\"\"\ntask_ref_mode = \"refuse\"\n\"\"\"\n";
    assert_eq!(mode_in(hidden), Ok(None));
    assert!(mode_in("[pm]\nl = [\n1,\n").is_err());
}

// #12897: a value other than a quoted `warn` or `refuse` is malformed.
#[test]
fn mode_in_refuses_a_malformed_value() {
    for v in [
        "\"strict\"",
        "refuse",
        "\"refuse",
        "\"refuse\" x",
        "\"Refuse\"",
        "1",
    ] {
        let got = mode_in(&format!("[pm]\ntask_ref_mode = {v}\n"));
        let want = format!("[pm] task_ref_mode is {v}, not \"warn\" or \"refuse\"");
        assert_eq!(got, Err(want), "{v}");
    }
}

// #12897: TASK_TAG_MODE and local/task-mode are named, then ignored.
#[test]
fn read_mode_names_each_removed_setting() {
    // #13308: the config says warn, so a removed setting that were read would show as refuse.
    let home = home_with(Some("[pm]\ntask_ref_mode = \"warn\"\n"));
    let checkout = tempfile::tempdir().expect("checkout");
    let env = env_at(home.path(), &[("TASK_TAG_MODE", "refuse")]);
    std::fs::create_dir_all(checkout.path().join("local")).expect("mkdir");
    std::fs::write(checkout.path().join("local/task-mode"), "refuse\n").expect("mode");
    let read = read_mode(&env, checkout.path());
    assert_eq!(read.mode, "warn", "both removed settings are ignored");
    let want = [removed("TASK_TAG_MODE"), removed("local/task-mode")];
    assert_eq!(read.notes, want);
    let home = home_with(Some("[pm]\ntask_ref_mode = \"refuse\"\n"));
    let quiet = tempfile::tempdir().expect("checkout");
    let read = read_mode(&env_at(home.path(), &[]), quiet.path());
    assert_eq!((read.mode, read.notes.len()), ("refuse", 0));
    let empty = env_at(home.path(), &[("TASK_TAG_MODE", "")]);
    let read = read_mode(&empty, quiet.path());
    assert!(read.notes.is_empty(), "an empty value is unset");
}

// #12897: an unreadable file or a malformed value is the default with one line.
// #13308: the default is refuse, so no fault downgrades the check to warn, as in tm.
#[test]
fn read_mode_falls_back_on_a_broken_config() {
    let checkout = tempfile::tempdir().expect("checkout");
    let home = home_with(Some("[pm]\ntask_ref_mode = \"strict\"\n"));
    let read = read_mode(&env_at(home.path(), &[]), checkout.path());
    let bad = "task_tag: [pm] task_ref_mode is \"strict\", not \"warn\" or \"refuse\"; \
               using the default (refuse)";
    assert_eq!((read.mode, read.notes), ("refuse", vec![bad.to_owned()]));
    // A directory where the file goes: present but unreadable.
    let base = home_with(None);
    let dir = base.path().join(".trusty-mpm/config.toml");
    std::fs::create_dir_all(dir).expect("dir");
    let read = read_mode(&env_at(base.path(), &[]), checkout.path());
    let unread = "task_tag: tm's config.toml could not be read; \
                  [pm] task_ref_mode uses the default (refuse)";
    assert_eq!((read.mode, read.notes), ("refuse", vec![unread.to_owned()]));
    // An unresolvable config dir (a relative override) reads the same way;
    // #13308: the home file says warn, so a read of it would show.
    let home = home_with(Some("[pm]\ntask_ref_mode = \"warn\"\n"));
    let env = env_at(home.path(), &[("TRUSTY_MPM_CONFIG_DIR", "rel/dir")]);
    let read = read_mode(&env, checkout.path());
    assert_eq!((read.mode, read.notes), ("refuse", vec![unread.to_owned()]));
}

// #13308: an empty or absent tm config refuses on the relay path, as tm does,
// and relay-check refuses a relay with no ledger task (exit 3).
#[test]
fn relay_refuses_by_default_on_an_empty_config() {
    let checkout = tempfile::tempdir().expect("checkout");
    let shadow = ShadowRoot::new(checkout.path());
    for file in [Some(""), None] {
        let home = home_with(file);
        let env = env_at(home.path(), &[]);
        let read = read_mode(&env, checkout.path());
        assert_eq!((read.mode, read.notes.len()), ("refuse", 0), "{file:?}");
        let args: Vec<String> = ["relay-check", "--kind", "task-assign", "go"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let got = main(&args, &env, checkout.path(), &shadow, 0.0);
        assert_eq!(got, (format!("REFUSED: {RELAY_MSG}\n"), 3), "{file:?}");
    }
}

// #12897: the command line reads the mode from the config and nowhere else;
// flags exempt, the text never does; only ledger ids pass.
#[test]
fn tag_relay_cli_mode_comes_from_the_config_only() {
    let refuse = home_with(Some("[pm]\ntask_ref_mode = \"refuse\"\n"));
    // #13308: warn is an explicit opt-out now; no key refuses.
    let warn = home_with(Some("[pm]\ntask_ref_mode = \"warn\"\n"));
    let checkout = tempfile::tempdir().expect("checkout");
    let shadow = ShadowRoot::new(checkout.path());
    let run = |env: &dyn Fn(&str) -> Option<String>, flag: Option<&str>, text: &str| {
        let mut args = vec!["relay-check", "--kind", "task-assign"];
        args.extend(flag);
        args.push(text);
        let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
        main(&args, env, checkout.path(), &shadow, 0.0)
    };
    let refused = (format!("REFUSED: {RELAY_MSG}\n"), 3);
    let r_env = env_at(refuse.path(), &[]);
    for miss in [
        "go",
        "go. Task: T93",
        "Task: zz-G00 go",
        "[Owner via Codex] go",
        "URGENT go",
    ] {
        assert_eq!(run(&r_env, None, miss), refused, "{miss}");
    }
    for hit in ["go. Task: zz-T0x@0101", "Task: zz-T0x go"] {
        assert_eq!(run(&r_env, None, hit), (String::new(), 0), "{hit}");
    }
    for flag in ["--owner", "--no-task", "--urgent"] {
        assert_eq!(run(&r_env, Some(flag), "go"), (String::new(), 0), "{flag}");
    }
    let warned = format!("WARN: {RELAY_MSG}\n");
    let w_env = env_at(warn.path(), &[]);
    assert_eq!(run(&w_env, None, "go"), (warned.clone(), 0));
    // The removed variable is named and ignored: still warn, still sent.
    let old = env_at(warn.path(), &[("TASK_TAG_MODE", "refuse")]);
    let note = removed("TASK_TAG_MODE");
    assert_eq!(run(&old, None, "go"), (format!("{note}\n{warned}"), 0));
    // `mode`, which relay.sh asks when relay-check itself fails.
    let mode = |env: &dyn Fn(&str) -> Option<String>, extra: &[&str]| {
        let mut args = vec!["mode".to_owned()];
        args.extend(extra.iter().map(|s| (*s).to_owned()));
        mode_verb(&args, env, checkout.path()).expect("the mode verb")
    };
    assert_eq!(mode(&r_env, &[]), ("refuse\n".to_owned(), String::new(), 0));
    assert_eq!(mode(&w_env, &[]), ("warn\n".to_owned(), String::new(), 0));
    assert_eq!(
        mode(&old, &[]),
        ("warn\n".to_owned(), format!("{note}\n"), 0)
    );
    assert_eq!(
        mode(&w_env, &["x"]).2,
        2,
        "an extra argument is a usage error"
    );
    let has_tag = ["has-tag".to_owned(), "go".to_owned()];
    assert_eq!(mode_verb(&has_tag, &w_env, checkout.path()), None);
}
