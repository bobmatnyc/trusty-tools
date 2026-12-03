//! The refresh layer's error arms through its public API (#12471 item a):
//! a gh failure, a cache write failure, a corrupt cache, a raising or
//! panicking fetch, and the stale-while-revalidate answer. gh is a fake;
//! every cache file lives in a temp dir.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use trusty_architect::build::refresh::{
    FetchOne, FetchOpts, GhCall, GhOutcome, GhRunner, PersistStatus, RefreshPool, RefreshRig,
};
use trusty_architect::build::{BuildRig, GhDirs};
use trusty_architect::{Clock, FakeClock};

const T0: f64 = 1_700_000_000.5;

/// One script entry: the argv substrings, the answers, the answers used.
type Entry = (Vec<&'static str>, Vec<GhOutcome>, usize);

/// Answers each call from the first entry whose substrings all occur in the
/// argv; an entry's answers are used in order, the last one repeating.
struct FakeGh {
    script: Mutex<Vec<Entry>>,
    calls: Mutex<Vec<GhCall>>,
}

impl FakeGh {
    fn new(script: Vec<(Vec<&'static str>, Vec<GhOutcome>)>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.into_iter().map(|(p, a)| (p, a, 0)).collect()),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.lock().expect("calls").len()
    }
}

impl GhRunner for FakeGh {
    fn run(&self, call: &GhCall) -> GhOutcome {
        self.calls.lock().expect("calls").push(call.clone());
        let line = call.argv.join(" ");
        let mut script = self.script.lock().expect("script");
        for (parts, answers, n) in script.iter_mut() {
            if parts.iter().all(|p| line.contains(p)) {
                let a = answers[(*n).min(answers.len() - 1)].clone();
                *n += 1;
                return a;
            }
        }
        exit(1, "", "unscripted call")
    }
}

fn exit(code: i32, stdout: &str, stderr: &str) -> GhOutcome {
    GhOutcome::Exit {
        code,
        stdout: stdout.into(),
        stderr: stderr.into(),
    }
}

fn runs_json(ids: &[u64]) -> String {
    let runs: Vec<Value> = ids
        .iter()
        .map(|i| {
            serde_json::json!({"databaseId": i, "displayTitle": format!("t{i}"), "status": "completed",
                "conclusion": "success", "headBranch": "feat/x-12", "headSha": "s0", "event": "push",
                "createdAt": "2023-11-14T20:00:00Z", "startedAt": "2023-11-14T20:00:00Z",
                "updatedAt": "2023-11-14T20:01:00Z", "url": format!("https://example.invalid/r/{i}"),
                "workflowName": "CI"})
        })
        .collect();
    serde_json::to_string(&runs).expect("runs")
}

fn rig() -> RefreshRig {
    RefreshRig {
        priority: vec!["org-a/alpha".into()],
        gh_dirs: GhDirs {
            default: "<cfg-a>".into(),
            by_owner: vec![("org-b".into(), "<cfg-b>".into())],
        },
    }
}

fn pool(gh: Arc<FakeGh>, clock: Arc<FakeClock>) -> RefreshPool {
    RefreshPool::with_workers(rig(), gh, clock, 1)
}

fn wait_at(now: f64, dir: Option<&std::path::Path>) -> FetchOpts {
    FetchOpts {
        now: Some(now),
        wait: true,
        cache_dir: dir.map(std::path::Path::to_path_buf),
        ..FetchOpts::default()
    }
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("json")
}

fn beta() -> Vec<String> {
    vec!["org-b/beta".to_owned()]
}

#[test]
fn gh_failure_keeps_the_cached_rows_and_reports_the_error() {
    let gh = FakeGh::new(vec![
        (
            vec!["run list"],
            vec![
                exit(0, &runs_json(&[1, 2]), ""),
                exit(1, "", "HTTP 500: down"),
            ],
        ),
        (vec!["pr list"], vec![exit(0, "[]", "")]),
    ]);
    let clock = Arc::new(FakeClock::new(T0));
    let p = pool(gh.clone(), clock.clone());
    let first = p.fetch_all(&beta(), wait_at(T0, None));
    clock.sleep(Duration::from_secs(301));
    let second = p.fetch_all(&beta(), wait_at(T0 + 301.0, None));
    let rows = json(&second.rows_json());
    let ids: Vec<u64> = rows[0][1]
        .as_array()
        .expect("runs")
        .iter()
        .map(|r| r["databaseId"].as_u64().expect("id"))
        .collect();
    assert_eq!(ids, [1, 2], "the failed refresh keeps the cached runs");
    assert_eq!(json(&first.rows_json())[0][1], rows[0][1]);
    let meta = json(&second.meta_json());
    assert_eq!(
        meta["errors"]["org-b/beta"],
        "org-b/beta run list: gh exit 1: HTTP 500: down"
    );
    assert_eq!(
        gh.calls
            .lock()
            .expect("calls")
            .last()
            .map(|c| c.config_dir.clone()),
        Some("<cfg-b>".into())
    );
}

#[test]
fn cache_write_failure_is_never_reported_as_saved() {
    let gh = FakeGh::new(vec![
        (vec!["run list"], vec![exit(0, &runs_json(&[7]), "")]),
        (vec!["pr list"], vec![exit(0, "[]", "")]),
    ]);
    let clock = Arc::new(FakeClock::new(T0));
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("build-repos.json");
    std::fs::create_dir(&file).expect("block the cache file with a directory");
    let p = pool(gh, clock.clone());
    let got = p.fetch_all(&beta(), wait_at(T0, Some(dir.path())));
    assert!(
        matches!(p.persist_status(), PersistStatus::Failed(_)),
        "{:?}",
        p.persist_status()
    );
    assert!(file.is_dir(), "nothing replaced the blocked path");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .expect("list")
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "the temp file is removed");
    assert_eq!(
        json(&got.rows_json())[0][1][0]["databaseId"],
        7,
        "the fresh rows are still served"
    );
    std::fs::remove_dir(&file).expect("unblock");
    clock.sleep(Duration::from_secs(300));
    p.fetch_all(&beta(), wait_at(T0 + 300.0, Some(dir.path())));
    assert_eq!(p.persist_status(), PersistStatus::Saved { at: T0 + 300.0 });
    let saved = json(&std::fs::read_to_string(&file).expect("saved"));
    assert_eq!(saved["schema"], 2);
    assert_eq!(saved["repos"]["org-b/beta"][1][0]["databaseId"], 7);
}

#[test]
fn corrupt_or_foreign_cache_is_ignored_then_replaced() {
    let stale = r#"{"schema": 1, "rate_until": 9999999999, "repos": {"org-b/beta": [1700000000.5, [{"databaseId": 99}], [], {}]}}"#;
    for seed in ["{not json", stale, "[1, 2]"] {
        let gh = FakeGh::new(vec![(vec!["run list"], vec![exit(1, "", "HTTP 500")])]);
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("build-repos.json");
        std::fs::write(&file, seed).expect("seed");
        let p = pool(gh.clone(), Arc::new(FakeClock::new(T0)));
        let got = p.fetch_all(&beta(), wait_at(T0, Some(dir.path())));
        assert_eq!(
            gh.calls(),
            1,
            "seed {seed}: the cache neither served the repo nor paused gh"
        );
        assert_eq!(json(&got.rows_json())[0][1], json("[]"), "seed {seed}");
        assert!(!p.backing_off(Some(T0)), "seed {seed}");
        let saved = json(&std::fs::read_to_string(&file).expect("saved"));
        assert_eq!(saved["schema"], 2, "seed {seed}");
    }
}

#[test]
fn a_raising_or_panicking_fetch_never_stops_the_other_repos() {
    let gh = FakeGh::new(vec![
        (vec!["run list"], vec![exit(0, &runs_json(&[3]), "")]),
        (vec!["pr list"], vec![exit(0, "[]", "")]),
    ]);
    let p = pool(gh, Arc::new(FakeClock::new(T0)));
    let inner = p.clone();
    let fetch_one: FetchOne = Arc::new(move |r: &str| match r {
        "org-a/raise" => Err("RuntimeError('boom')".into()),
        "org-a/panic" => panic!("fetch exploded"),
        _ => inner.fetch_with_prior(r),
    });
    let repos: Vec<String> = ["org-a/raise", "org-a/panic", "org-b/beta"]
        .map(String::from)
        .to_vec();
    let opts = FetchOpts {
        fetch_one: Some(fetch_one),
        ..wait_at(T0, None)
    };
    let got = p.fetch_all(&repos, opts);
    let meta = json(&got.meta_json());
    assert_eq!(meta["done"], 3);
    assert_eq!(meta["errors"]["org-a/raise"], "RuntimeError('boom')");
    assert_eq!(
        meta["errors"]["org-a/panic"],
        "PanicException('fetch exploded')"
    );
    assert_eq!(json(&got.rows_json())[2][1][0]["databaseId"], 3);
}

#[test]
fn fetch_all_serves_the_cache_while_a_refresh_runs() {
    let gh = FakeGh::new(vec![]);
    let p = pool(gh.clone(), Arc::new(FakeClock::new(T0)));
    let (tx, rx) = mpsc::channel::<()>();
    let rx = Arc::new(Mutex::new(rx));
    let inner = p.clone();
    let fetch_one: FetchOne = Arc::new(move |r: &str| {
        rx.lock().expect("rx").recv().expect("release");
        inner.fetch_with_prior(r)
    });
    let opts = FetchOpts {
        now: Some(T0),
        fetch_one: Some(fetch_one),
        ..FetchOpts::default()
    };
    let got = p.fetch_all(&beta(), opts.clone());
    assert_eq!(
        json(&got.meta_json()),
        json(
            r#"{"refreshing": true, "done": 0, "total": 1, "stale": true, "age_s": null, "errors": {}}"#
        )
    );
    assert_eq!(got.rows_json(), "[]");
    tx.send(()).expect("release the refresh");
    let done = p.fetch_all(&beta(), FetchOpts { wait: true, ..opts });
    assert_eq!(json(&done.meta_json())["refreshing"], false);
    assert_eq!(gh.calls(), 1, "one refresh, one gh call");
}

#[test]
fn build_with_refresh_feeds_rows_and_meta_to_build_json() {
    let gh = FakeGh::new(vec![
        (vec!["run list"], vec![exit(0, &runs_json(&[5]), "")]),
        (vec!["pr list"], vec![exit(0, "[]", "")]),
    ]);
    let p = pool(gh, Arc::new(FakeClock::new(T0)));
    p.fetch_all(&beta(), wait_at(T0, None));
    let build_rig = BuildRig {
        owner_label: "Owner".into(),
        runner_host: "GATE".into(),
        runner_match: "evo".into(),
    };
    let input = format!(
        r#"{{"now": {T0}, "days": 1, "rows": [["ignored", [], []]], "meta": {{"bogus": 1}}}}"#
    );
    let out =
        trusty_architect::build::refresh::build_with_refresh(&input, &build_rig, &p, &beta(), None)
            .expect("build");
    let v = json(&out);
    assert_eq!(v["meta"]["stale"], false);
    assert_eq!(v["meta"]["age_s"], 0);
    let ids: Vec<&Value> = v["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| &i["id"])
        .collect();
    assert_eq!(ids, [&Value::from("5")]);
}
