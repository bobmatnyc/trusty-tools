//! #12285: `morning_brief.py` / `dream_catchup.py` goldens replay against the port.
//!
//! `fixtures/briefs/gen.py` recorded the scripts on this fixture tree (host
//! zone `America/Chicago`); the owner's name reads `Owner` and temp paths
//! `ROOT`. The dream digest's store is read through the crate's `Store`, as
//! the binary reads it. The golden's `source` names the Architect freeze
//! commit the scripts came from (#12285).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value, json};

mod golden_source;
use golden_source::source_problems;
use trusty_architect::FakeClock;
use trusty_architect::briefs::cred::looks_like_credential;
use trusty_architect::briefs::dream::{
    Answer, answered_items, due, last_logged, owner_prompts, pruned_path, render,
};
use trusty_architect::briefs::dream_cli::{Options, run};
use trusty_architect::briefs::morning::{host_zone, resolve, step};
use trusty_architect::dashboard::Store;
use trusty_architect::dashboard::store::{Format, ListQuery};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/briefs")
}

fn golden() -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixtures().join("golden.json")).unwrap()).unwrap()
}

fn chicago() -> trusty_architect::poller::steps::usage::Zone {
    host_zone(Some("America/Chicago"), None)
}

/// `<c*N>`: N copies of c (the corpus keeps no credential-shaped literal).
fn expand(t: &str) -> String {
    let mut out = String::new();
    let mut rest = t;
    while let Some(i) = rest.find('<') {
        let Some(j) = rest[i..].find('>') else { break };
        let body = &rest[i + 1..i + j];
        match body
            .rsplit_once('*')
            .and_then(|(c, n)| n.parse::<usize>().ok().map(|n| (c, n)))
        {
            Some((c, n)) => {
                out.push_str(&rest[..i]);
                out.push_str(&c.repeat(n));
            }
            None => out.push_str(&rest[..=i + j]),
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out
}

#[test]
fn morning_brief_matches_python_goldens() {
    let g = golden();
    for r in g["resolve"].as_array().unwrap() {
        let s = r["settings"].clone();
        let c = resolve(if s.is_null() { None } else { Some(&s) }, chicago());
        let got = json!({"enabled": c.enabled, "time": c.time, "days": c.days.iter().collect::<Vec<_>>(), "tz": c.tz.name(), "warnings": c.warnings});
        assert_eq!(got, r["got"], "resolve {s}");
    }
    for h in g["host"].as_array().unwrap() {
        let link = h["link"].as_str().unwrap();
        let target = (!link.is_empty()).then(|| format!("/usr/share/zoneinfo/{link}"));
        assert_eq!(
            host_zone(h["tz"].as_str(), target.as_deref()).name(),
            h["got"],
            "host {h}"
        );
    }
    for s in g["step"].as_array().unwrap() {
        let cfg = resolve(Some(&s["settings"]), chicago());
        let mut state: Map<String, Value> = s["state"].as_object().unwrap().clone();
        let got = step(&mut state, s["now"].as_f64().unwrap(), &cfg).map_or(Value::Null, |d| {
            json!({"date": d.date, "start": d.start, "end": d.end, "time": d.time, "tz": d.tz, "warnings": d.warnings})
        });
        assert_eq!(got, s["got"], "step {}", s["name"]);
        assert_eq!(
            Value::Object(state),
            s["state_after"],
            "step state {}",
            s["name"]
        );
    }
}

#[test]
fn cred_matches_python_on_the_corpus() {
    let mut wrong = Vec::new();
    for c in golden()["cred"].as_array().unwrap() {
        let t = c["template"].as_str().unwrap();
        if looks_like_credential(&expand(t)) != c["got"].as_bool().unwrap() {
            wrong.push(format!("{t:?} want {}", c["got"]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn answers_json(rows: &[Answer]) -> Value {
    Value::Array(rows.iter().map(|a| json!({"id": a.id, "at": a.at, "kind": a.kind, "answer": a.answer, "title": a.title, "rec": a.rec})).collect())
}

#[test]
fn dream_digest_matches_python_goldens() {
    let g = golden();
    let tr = fixtures().join("transcripts");
    let store = fixtures().join("store/owner-queue");
    let since = last_logged(&fixtures().join("dream-log.md"));
    assert_eq!(since.map_or(Value::Null, |s| json!(s)), g["last_logged"]);
    for (label, want) in g["prompts"].as_object().unwrap() {
        let s = want["since"].as_f64();
        let (p, d) = owner_prompts(&tr, s).unwrap();
        let got = json!({"since": s, "prompts": p.iter().map(|(t, x)| json!([t, x])).collect::<Vec<_>>(), "dropped": d});
        assert_eq!(&got, want, "prompts {label}");
    }
    let live: Vec<(String, Map<String, Value>)> = Store::new(&store, Format::Dir)
        .list("items", &ListQuery::default())
        .unwrap()
        .into_iter()
        .map(|d| (d.id, d.data))
        .collect();
    let pruned = pruned_path(&store);
    for (label, s) in [("none", None), ("logged", since)] {
        assert_eq!(
            answers_json(&answered_items(&live, &pruned, s).unwrap()),
            g["answers"][label],
            "answers {label}"
        );
    }
    let (p, d) = owner_prompts(&tr, since).unwrap();
    let rows = answered_items(&live, &pruned, since).unwrap();
    assert_eq!(
        render("2026-11-30", since, &p, d, &rows, "Owner"),
        g["render"]["logged"].as_str().unwrap()
    );
    assert_eq!(
        render("2026-11-30", None, &[], 0, &[], "Owner"),
        g["render"]["empty"].as_str().unwrap()
    );
    let kinds = ["rec", "rec", "rec", "rec", "rec", "other", "free", "free"];
    let synth: Vec<Answer> = kinds
        .iter()
        .enumerate()
        .map(|(i, k)| Answer {
            id: Some(format!("S{i}")),
            at: 0.0,
            kind: k,
            answer: "a".into(),
            title: "t".into(),
            rec: None,
        })
        .collect();
    assert_eq!(
        render("2026-11-30", None, &[], 0, &synth, "Owner"),
        g["render"]["pct"].as_str().unwrap()
    );
    for d in g["due"].as_array().unwrap() {
        let tz = resolve(Some(&d["settings"]), chicago()).tz;
        let mut state = d["state"].as_object().unwrap().clone();
        let got = due(&mut state, d["now"].as_f64().unwrap(), tz).map_or(
            Value::Null,
            |(date, time, tz)| json!({"date": date, "time": time, "tz": tz}),
        );
        assert_eq!(got, d["got"], "due {}", d["name"]);
        assert_eq!(
            Value::Object(state),
            d["state_after"],
            "due state {}",
            d["name"]
        );
    }
}

#[test]
fn dream_cli_matches_python_goldens() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let checkout = root.join("arch");
    std::fs::create_dir_all(&checkout).unwrap();
    let store = fixtures().join("store/owner-queue");
    let environ = vec![
        ("TZ".to_owned(), "America/Chicago".to_owned()),
        ("HOME".to_owned(), root.to_string_lossy().into_owned()),
    ];
    // 2026-11-30T03:00:00Z: still 2026-11-29 in Chicago.
    let clock = Arc::new(FakeClock::new(1_796_007_600.0));
    for c in golden()["cli"].as_array().unwrap() {
        let out_dir = root.join("out");
        let _ = std::fs::remove_dir_all(&out_dir);
        let mut args: Vec<String> = c["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_owned())
            .collect();
        let flags = !args.iter().any(|a| a == "-h" || a == "--bogus");
        if flags {
            for (k, v) in [
                ("--out", out_dir.clone()),
                ("--root", store.clone()),
                ("--transcripts", fixtures().join("transcripts")),
                ("--log", fixtures().join("dream-log.md")),
            ] {
                args.push(k.to_owned());
                args.push(v.to_string_lossy().into_owned());
            }
        }
        let opts = Options {
            checkout: Some(checkout.clone()),
            environ: environ.clone(),
            clock: clock.clone(),
        };
        let out = run(&args, &opts);
        let shown = |s: &str| s.replace(&root.to_string_lossy().into_owned(), "ROOT");
        assert_eq!(
            out.code as i64,
            c["code"].as_i64().unwrap(),
            "{args:?}: {}",
            out.stderr
        );
        assert_eq!(
            shown(&out.stdout),
            c["stdout"].as_str().unwrap(),
            "{args:?}"
        );
        if let Some(err) = c.get("stderr") {
            assert_eq!(shown(&out.stderr), err.as_str().unwrap(), "{args:?}");
        }
        if let Some(files) = c.get("files").and_then(Value::as_object) {
            for (name, body) in files {
                let got = std::fs::read_to_string(out_dir.join(name)).unwrap();
                assert_eq!(shown(&got), body.as_str().unwrap(), "{args:?} {name}");
            }
        }
    }
}

#[test]
fn briefs_golden_records_its_source() {
    assert_eq!(source_problems(&golden()), Vec::<String>::new());
    assert!(
        !source_problems(&json!({})).is_empty(),
        "a golden with no source must fail"
    );
}
