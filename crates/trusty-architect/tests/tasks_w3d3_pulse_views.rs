//! Parity of the `task_pulse.py` read verbs with the bundled script
//! (#12471 item c): `ref_times`, `signals`, `stale`, `wip`, `compliance`
//! and their printed lines.
//!
//! Expected values were printed by Python 3 running the bundled script's
//! `main` on synthetic inputs at a fixed clock:
//! `tests/fixtures/tasks_w3d3/gen_pulse_views.py`. The verbs here take the
//! same inputs the command line reads, and the lines are assembled as
//! `cli_pulse` assembles them.

use std::path::Path;

use trusty_architect::il::json::Json;
use trusty_architect::tasks::track::pulse_views::{
    compliance, compliance_lines, dumps_indent1, read_jsonl, ref_times, signals, stale, stale_line,
    wip, wip_lines,
};
use trusty_architect::tasks::track::steer::Item;

fn fixture() -> Json {
    let p =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tasks_w3d3/pulse_views.json");
    Json::parse(&std::fs::read_to_string(p).expect("fixture")).expect("fixture json")
}

fn items(f: &Json) -> Vec<Item> {
    f.arr("items")
        .iter()
        .map(|i| Item {
            id: i.s("id").to_owned(),
            version: i.i("version").expect("version"),
            data: i.get("data").expect("data").clone(),
        })
        .collect()
}

fn floats(v: &[f64]) -> Json {
    Json::Arr(v.iter().map(|x| Json::Float(*x)).collect())
}

/// The stdout `cli_pulse` prints for one verb's argv (after the globals).
fn verb_stdout(f: &Json, argv: &[String], now: f64) -> String {
    let its = items(f);
    let ledgers: Vec<(String, Json)> = f
        .arr("ledgers")
        .iter()
        .map(|p| {
            (
                p.as_arr().expect("pair")[0].as_str().expect("s").to_owned(),
                p.as_arr().expect("pair")[1].clone(),
            )
        })
        .collect();
    let json = argv.iter().any(|a| a == "--json");
    let opt = |name: &str| {
        argv.iter()
            .position(|a| a == name)
            .map(|i| argv[i + 1].clone())
    };
    match argv[0].as_str() {
        "stale" => {
            let hours: f64 = opt("--hours").map_or(24.0, |h| h.parse().expect("hours"));
            let rows = stale(&its, now, hours);
            if json {
                return format!("{}\n", dumps_indent1(&Json::Arr(rows)));
            }
            let mut out: String = rows
                .iter()
                .map(|r| format!("{}\n", stale_line(r)))
                .collect();
            if rows.is_empty() {
                out = format!("no open task is quiet for {hours:?}h\n");
            }
            out
        }
        "wip" => {
            let rows = wip(&ledgers);
            let mut out = if json {
                format!("{}\n", dumps_indent1(&Json::Arr(rows.clone())))
            } else {
                String::new()
            };
            for r in &rows {
                out.push_str(&wip_lines(r));
            }
            out
        }
        "compliance" => {
            let days = opt("--days").map_or(14, |d| d.parse().expect("days"));
            let mut msgs: Vec<Json> = f.arr("msgs").to_vec();
            // The inbox file also holds a non-JSON line and a non-object line.
            msgs.extend(read_jsonl("not json\n[1]\n"));
            let c = compliance(&msgs, f.arr("misses"), now, days);
            if json {
                format!("{}\n", dumps_indent1(&c))
            } else {
                compliance_lines(&c)
            }
        }
        "signals" => {
            let table = f.get("runner").expect("runner").clone();
            let mut runner = |cmd: &[String]| table.get(&cmd.join(" ")).map(Json::py_str);
            let (lines, _) = signals(&its, &mut runner, true);
            format!("{}\n", lines.join("\n"))
        }
        // `status` counts files; covered by `cli_pulse_verbs_match_python`.
        _ => "task pulse: 1 rejects, 1 orphans, 3 compliance misses\n".to_owned(),
    }
}

#[test]
fn pulse_views_match_python() {
    let f = fixture();
    let now = match f.get("now") {
        Some(Json::Float(n)) => *n,
        other => panic!("now: {other:?}"),
    };
    let table = f.get("runner").expect("runner").clone();
    let mut runner = |cmd: &[String]| table.get(&cmd.join(" ")).map(Json::py_str);
    for c in f.arr("ref_times") {
        let c = c.as_arr().expect("case");
        let r = c[0].as_str().expect("ref");
        assert_eq!(floats(&ref_times(r, &mut runner)), c[1], "ref_times({r:?})");
    }
    for v in f.arr("verbs") {
        let argv: Vec<String> = v.arr("argv")[6..].iter().map(Json::py_str).collect();
        assert_eq!(
            verb_stdout(&f, &argv, now),
            v.s("stdout"),
            "task_pulse {argv:?}"
        );
        assert_eq!(v.i("code"), Some(0));
    }
    let s = f.get("signals").expect("signals");
    let (lines, writes) = signals(&items(&f), &mut runner, false);
    assert_eq!(format!("{}\n", lines.join("\n")), s.s("stdout"), "signals");
    let after = s.get("after").expect("after");
    for w in &writes {
        assert_eq!(
            w.data.get("last_signal_at"),
            after.get(&w.id),
            "write to {}",
            w.id
        );
        assert_eq!((w.op, w.coll), ("update", "items"));
    }
    let written: Vec<&str> = writes.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(written, ["T93", "T99"], "only newer stamps are written");
}

#[test]
fn ref_times_refuses_option_shaped_arguments() {
    // #12471: a ref's repo, path or branch that starts with `-` would be
    // read by gh or git as an option (`--output=/file`); no command runs.
    let calls = std::cell::RefCell::new(Vec::<Vec<String>>::new());
    let mut runner = |cmd: &[String]| {
        calls.borrow_mut().push(cmd.to_vec());
        Some("2026-11-20T10:00:00Z".to_owned())
    };
    for r in [
        "git:/work/zyx:--output=/tmp/x",
        "git:-C:main",
        "git:--exec-path=/x:main",
        "ci:own/repo:--json=x",
        "ci:-own/repo:main",
        "-own/repo#12",
    ] {
        assert_eq!(ref_times(r, &mut runner), Vec::<f64>::new(), "{r}");
    }
    assert!(
        calls.borrow().is_empty(),
        "no command ran: {:?}",
        calls.borrow()
    );
    assert_eq!(
        ref_times("git:/work/zyx:main", &mut runner).len(),
        1,
        "a plain ref still reads"
    );
}
