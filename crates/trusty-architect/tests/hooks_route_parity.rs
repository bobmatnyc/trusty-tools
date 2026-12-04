//! #12599 PR 4 (AC4): every Architect hook entry, before and after, on
//! recorded inputs.
//!
//! Why: AC4 of #12599: "Every current hook keeps its output, proved by a
//! before-and-after comparison on recorded inputs." `fixtures/hooks/
//! golden_route.json` holds what each `.claude/settings.json` entry printed
//! when run as the settings run it (the `.sh` wrapper, its session gate and
//! the frozen Python) on synthetic worlds (`fixtures/hooks/gen_route.py`).
//! What: each case rebuilds its world at the golden's path length and
//! routes its payload through `route::run_with` with a fixed clock, the
//! case's tmux answer and the knob the cutover sets
//! (`ARCHITECT_HOOKS_SOURCES=live`). Per entry, the embedded rule that
//! replaces it, run alone, prints the entry's bytes (and the datg spill);
//! with every embedded rule, the event prints its entries' outputs as one
//! document (`route::merge`).
//! Test: `every_hook_entry_keeps_its_output_through_its_rule`,
//! `every_event_prints_its_entries_as_one_document`,
//! `route_golden_records_its_source`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use trusty_architect::FakeClock;
use trusty_architect::hooks::cli::{self, Printed};
use trusty_architect::hooks::route::{self, run_with};
use trusty_architect::hooks::rules::{RuleSet, load};
use trusty_architect::secondary::cli::Options;

const SPILL: &str = ".trusty-mpm/datg-session-start.txt";
/// The Architect checkout commit the golden was recorded from (#12599 PR 3's baseline).
const BASELINE: &str = "46b4c60a9634907b57897135798bdf241256ca70";

fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks/golden_route.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("golden")).expect("golden json")
}

fn text<'v>(v: &'v Value, key: &str) -> &'v str {
    v[key]
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

/// The case's world in a checkout whose path has the golden's `w_len` characters.
fn world(g: &Value, case: &Value) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path().canonicalize().expect("canonical");
    let len = usize::try_from(g["w_len"].as_u64().expect("w_len")).expect("len");
    let pad = len - root.to_str().expect("utf-8 path").len() - "/w".len();
    let w = root.join(format!("w{}", "x".repeat(pad)));
    // The transcript folder name of a session whose cwd is the checkout.
    let proj = w.to_str().expect("utf-8 path").replace(['/', '.'], "-");
    for (rel, body) in case["files"].as_object().expect("files") {
        let p = w.join(rel.replace("<PROJ>", &proj));
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, fill(body.as_str().expect("file text"), &w)).expect("write");
    }
    std::fs::create_dir_all(w.join(".trusty-mpm")).expect("spill dir");
    assert_eq!(w.to_str().expect("utf-8 path").len(), len);
    (dir, w)
}

fn fill(s: &str, w: &Path) -> String {
    s.replace("<W>", w.to_str().expect("utf-8 path"))
}

/// The case's payload routed through `set` in `w`, as the binary routes it.
fn routed(g: &Value, case: &Value, w: &Path, set: &RuleSet) -> Printed {
    let tmux = case["tmux"].as_str().map(str::to_owned);
    let mut vars = vec![
        (
            "HOME".to_owned(),
            w.join("no-home").to_string_lossy().into_owned(),
        ),
        ("TZ".to_owned(), "UTC".to_owned()),
        ("ARCHITECT_HOOKS_SOURCES".to_owned(), "live".to_owned()),
    ];
    let mut add = |set: &Value| {
        for (k, v) in set.as_object().expect("env") {
            vars.push((k.clone(), fill(v.as_str().expect("env value"), w)));
        }
    };
    add(&g["env"]);
    if tmux.is_some() {
        add(&g["tmux_env"]);
    }
    let lookup = vars.clone();
    let env = move |k: &str| lookup.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let pane = |_: &str| tmux.clone();
    let deps = cli::Deps {
        env: &env,
        cwd: w,
        checkout: Some(w),
        clock: Arc::new(FakeClock::new(g["now"].as_f64().expect("now"))),
        pane_session: &pane,
    };
    let session = |_: Option<Duration>| tmux.clone();
    let guard = Options::resolve(vars, Some(w.to_path_buf()));
    let r = route::Deps {
        hooks: &deps,
        session: &session,
        guard: &guard,
        started: Instant::now(),
    };
    run_with(fill(text(case, "stdin"), w).as_bytes(), set, &r)
}

fn entries(case: &Value) -> &Vec<Value> {
    case["entries"].as_array().expect("entries")
}

/// Why: AC4, per hook: the rule that replaces a settings entry prints what
/// the entry prints today, gate and all.
/// What: per case and entry, a fresh world and the embedded set cut to the
/// entry's rule id; stdout and, for the datg entry, the spill file are
/// byte for byte the golden's.
/// Test: this test.
#[test]
fn every_hook_entry_keeps_its_output_through_its_rule() {
    let g = golden();
    let mut misses = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = text(case, "name");
        for e in entries(case) {
            let id = text(e, "id");
            let (_d, w) = world(&g, case);
            let mut set = load(Some(&w)).0;
            set.rules.retain(|r| r.id == id);
            assert_eq!(set.rules.len(), 1, "{name}: no embedded rule {id}");
            let out = routed(&g, case, &w, &set);
            let want = fill(text(e, "stdout"), &w);
            if out.stdout != want {
                misses.push(format!(
                    "{name} {id}: stdout\n got: {:?}\nwant: {want:?}\nstderr: {}",
                    out.stdout, out.stderr
                ));
            }
            if let Some(spill) = e.get("spill") {
                let got = std::fs::read_to_string(w.join(SPILL)).ok();
                let want = spill.as_str().map(|s| fill(s, &w));
                if got != want {
                    misses.push(format!("{name} {id}: spill\n got: {got:?}\nwant: {want:?}"));
                }
            }
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

/// The router's merge contract (`route::merge`), restated as the oracle:
/// `reason`s and `additionalContext`s joined by newlines, every other key
/// first-wins.
fn merged(docs: &[String]) -> Value {
    let (mut top, mut inner) = (Map::new(), Map::new());
    let (mut reasons, mut context) = (Vec::new(), Vec::new());
    for doc in docs {
        let v: Value = serde_json::from_str(doc).expect("an entry prints one JSON object");
        for (k, v) in v.as_object().expect("object") {
            match (k.as_str(), v) {
                ("reason", Value::String(s)) => reasons.push(s.clone()),
                ("hookSpecificOutput", Value::Object(h)) => {
                    for (hk, hv) in h {
                        match (hk.as_str(), hv) {
                            ("additionalContext", Value::String(s)) => context.push(s.clone()),
                            _ => {
                                inner.entry(hk.clone()).or_insert_with(|| hv.clone());
                            }
                        }
                    }
                }
                _ => {
                    top.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
    }
    if !reasons.is_empty() {
        top.insert("reason".into(), Value::from(reasons.join("\n")));
    }
    if !context.is_empty() {
        inner.insert("additionalContext".into(), Value::from(context.join("\n")));
    }
    if !inner.is_empty() {
        top.insert("hookSpecificOutput".into(), Value::Object(inner));
    }
    Value::Object(top)
}

/// Why: AC1 and AC4 together: one binary per event replaces the event's
/// entries, and Claude Code reads one document per hook command.
/// What: per case, a fresh world and every embedded rule. No entry prints:
/// nothing. One entry prints: its bytes. More: one JSON object equal to the
/// entries' outputs merged in rule order, ending in a newline.
/// Test: this test.
#[test]
fn every_event_prints_its_entries_as_one_document() {
    let g = golden();
    let mut misses = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = text(case, "name");
        let (_d, w) = world(&g, case);
        let set = load(Some(&w)).0;
        let order: Vec<&str> = set.rules.iter().map(|r| r.id.as_str()).collect();
        let mut printed: Vec<(usize, String)> = entries(case)
            .iter()
            .map(|e| {
                let id = text(e, "id");
                let at = order.iter().position(|o| *o == id).expect("rule");
                (at, fill(text(e, "stdout"), &w))
            })
            .filter(|(_, s)| !s.is_empty())
            .collect();
        printed.sort_by_key(|(at, _)| *at);
        let docs: Vec<String> = printed.into_iter().map(|(_, s)| s).collect();
        let out = routed(&g, case, &w, &set);
        let ok = match docs.as_slice() {
            [] => out.stdout.is_empty(),
            [one] => out.stdout == *one,
            many => {
                out.stdout.ends_with('\n')
                    && serde_json::from_str::<Value>(&out.stdout).ok() == Some(merged(many))
            }
        };
        if !ok {
            misses.push(format!(
                "{name}: got {:?}\nwant {docs:?}\nstderr: {}",
                out.stdout, out.stderr
            ));
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names the baseline commit and every wrapper and script
/// the entries run; only the two wrappers that name the live checkout by
/// path were pointed at the world, once each.
/// Test: this test.
#[test]
fn route_golden_records_its_source() {
    let g = golden();
    assert_eq!(g["source"]["commit"], BASELINE);
    for s in [
        "datg-hook.sh",
        "ilio-start.sh",
        "ilio-stop.sh",
        "dash-footer-stop.sh",
        "pending-answers-hook.sh",
        "secondary-guard.sh",
        "secondary-guard.py",
        "datg.py",
        "ilio-start.py",
        "ilio-stop.py",
        "dash-footer-stop.py",
        "pending_hook_dedupe.py",
    ] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
    for s in ["pending-answers-hook.sh", "dash-footer-stop.sh"] {
        assert_eq!(g["repointed"][s], 1, "{s}");
    }
    let events: Vec<&str> = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .map(|c| text(c, "event"))
        .collect();
    for e in [
        "PreToolUse",
        "PostToolUse",
        "UserPromptSubmit",
        "SessionStart",
        "Stop",
    ] {
        assert!(events.contains(&e), "no {e} case");
    }
}
