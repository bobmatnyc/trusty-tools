//! The mouse-event gate (#13511): the sampled points, the refusals of
//! [`check`], and [`SystemHitTester`] on stand-in programs. The broker
//! pipeline is in `tests/pointer.rs` and `tests/pointer_options.rs`.

use std::cell::Cell;
use std::time::Duration;

use trusty_common::exec_stub::write_executable;
use trusty_computer::hit_test::{
    DRAG_STEP, GRID_STEP, HitTester, MAX_POINTS, Point, SystemHitTester, along, check, over,
};
use trusty_computer::host::Display;
use trusty_computer::window_order::{NOTIFICATION, REFUSAL, UNAVAILABLE, WindowRecord};

const GRANTED: u64 = 1;
const OTHER: u64 = 9;
const BANNER: u64 = 19;

fn win(window_id: u64, x: f64, width: f64) -> WindowRecord {
    WindowRecord {
        window_id,
        pid: 7,
        layer: 0,
        x,
        y: 100.0,
        width,
        height: 200.0,
    }
}

/// Answers the same thing for every query.
struct Fixed(Result<Vec<u64>, String>);

impl HitTester for Fixed {
    fn windows_at(&self, _: &[Point]) -> Result<Vec<u64>, String> {
        self.0.clone()
    }
}

/// The [`check`] code of three points answered `answer`; `None` when it passes.
fn code(answer: Result<Vec<u64>, String>) -> Option<&'static str> {
    let windows = [BANNER, OTHER, GRANTED].map(|id| win(id, 0.0, 400.0));
    let points = [(1.0, 1.0), (2.0, 2.0), (3.0, 3.0)];
    let banner = |w: &WindowRecord| w.window_id == BANNER;
    let reread = || -> Result<Vec<WindowRecord>, String> { Ok(windows.to_vec()) };
    check(&Fixed(answer), &windows, GRANTED, &points, &banner, &reread)
        .err()
        .map(|(c, _)| c)
}

#[test]
fn only_the_granted_window_at_every_point_passes() {
    let (g, o, b) = (GRANTED, OTHER, BANNER);
    assert_eq!(code(Ok(vec![g, g, g])), None);
    for (label, answer, want) in [
        ("another window at one point", Ok(vec![g, o, g]), REFUSAL),
        ("no window at one point", Ok(vec![g, g, 0]), REFUSAL),
        ("a window not in the list", Ok(vec![77, g, g]), REFUSAL),
        ("a notification", Ok(vec![g, b, g]), NOTIFICATION),
        ("a notification and an app", Ok(vec![b, o, g]), REFUSAL),
        ("a notification and no window", Ok(vec![b, 0, g]), REFUSAL),
        ("too few answers", Ok(vec![g, g]), UNAVAILABLE),
        ("too many answers", Ok(vec![g, g, g, g]), UNAVAILABLE),
        ("no answer", Ok(vec![]), UNAVAILABLE),
        (
            "a failed query",
            Err("no window server".into()),
            UNAVAILABLE,
        ),
    ] {
        assert_eq!(code(answer), Some(want), "{label}");
    }
}

/// A window that came up after the list was read: one re-read names it, so a
/// banner keeps its own code. It is never let through, and a list without an
/// unknown window is not read again.
#[test]
fn a_window_newer_than_the_list_is_named_by_one_reread() {
    let banner = |w: &WindowRecord| w.window_id == BANNER;
    let listed = [win(GRANTED, 0.0, 400.0)];
    let points = [(1.0, 1.0), (2.0, 2.0)];
    let ask = |hits: Vec<u64>, fresh: Result<Vec<WindowRecord>, String>| {
        let reads = Cell::new(0);
        let reread = || {
            reads.set(reads.get() + 1);
            fresh.clone()
        };
        let got = check(
            &Fixed(Ok(hits)),
            &listed,
            GRANTED,
            &points,
            &banner,
            &reread,
        );
        (got.err().map(|(c, _)| c), reads.get())
    };
    let with = |id: u64| Ok(vec![win(id, 0.0, 400.0), win(GRANTED, 0.0, 400.0)]);
    let (g, o, b) = (GRANTED, OTHER, BANNER);
    assert_eq!(ask(vec![b, b], with(b)), (Some(NOTIFICATION), 1));
    assert_eq!(ask(vec![o, g], with(o)), (Some(REFUSAL), 1));
    assert_eq!(ask(vec![b, g], with(o)), (Some(REFUSAL), 1), "still gone");
    assert_eq!(ask(vec![b, g], Err("no list".into())), (Some(REFUSAL), 1));
    assert_eq!(ask(vec![0, g], with(o)), (Some(REFUSAL), 0), "no window");
    assert_eq!(ask(vec![g, g], with(o)), (None, 0), "nothing to name");
}

/// Points that cannot be asked refuse, whatever the tester would say.
#[test]
fn unusable_points_are_refused() {
    for points in [
        vec![],
        vec![(f64::NAN, 1.0)],
        vec![(1.0, f64::INFINITY)],
        vec![(1.0, 1.0); MAX_POINTS + 1],
    ] {
        let all = Fixed(Ok(vec![GRANTED; points.len()]));
        let none = |_: &WindowRecord| false;
        let got = check(&all, &[], GRANTED, &points, &none, &|| Ok(vec![]));
        assert_eq!(got.err().map(|(c, _)| c), Some(UNAVAILABLE));
    }
}

#[test]
fn drag_samples_keep_both_ends_and_the_step() {
    let path = [(105.0, 106.0), (150.0, 160.0)];
    let got = along(&path).expect("samples");
    assert_eq!(got.first(), Some(&path[0]));
    assert_eq!(got.last(), Some(&path[1]));
    for pair in got.windows(2) {
        let gap = (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1);
        assert!(gap <= DRAG_STEP + 1e-6, "{gap}");
    }
    assert_eq!(along(&path[..1]), Ok(vec![path[0]]), "a scroll's one point");
    assert_eq!(along(&[path[0], path[0]]), Ok(vec![path[0]; 2]));
    for end in [
        f64::NAN,
        f64::INFINITY,
        DRAG_STEP * (MAX_POINTS as f64 + 2.0),
    ] {
        let got = along(&[(0.0, 0.0), (end, 0.0)]);
        assert_eq!(got.err().map(|(c, _)| c), Some(UNAVAILABLE), "{end}");
    }
}

#[test]
fn grid_covers_the_window_on_its_displays() {
    let display = Display {
        id: 1,
        main: true,
        x: 0.0,
        y: 0.0,
        width: 1000.0,
        height: 1000.0,
        pixel_width: 1000,
        pixel_height: 1000,
    };
    // 390 x 200 points: ten columns of 39, five rows of 40.
    let inside = over(&win(GRANTED, 100.0, 390.0), &[display]).expect("grid");
    assert_eq!(inside.len(), 50);
    assert_eq!(inside[0], (100.0 + 39.0 / 2.0, 100.0 + GRID_STEP / 2.0));
    // Half off the display: only the centres on it are asked.
    let half = win(GRANTED, 800.0, 400.0);
    let kept = over(&half, &[display]).expect("grid");
    assert_eq!(kept.len(), 25);
    assert!(kept.iter().all(|(x, _)| *x < 1000.0));
    assert_eq!(over(&half, &[]).map(|p| p.len()), Ok(50), "no display list");
    let off = over(&win(GRANTED, 2000.0, 400.0), &[display]);
    assert_eq!(off, Ok(vec![]), "check refuses an empty set");
    let huge = over(&win(GRANTED, 0.0, 1e12), &[]);
    assert_eq!(huge.err().map(|(c, _)| c), Some(UNAVAILABLE));
}

/// The real tester on a stand-in for `osascript`: numbers are read in order;
/// a failed exit, a hang, a non-number, a negative number, an overlong answer
/// and a missing program are errors.
#[test]
fn system_hit_tester_fails_closed() {
    let ask = |body: &str, timeout: Duration| {
        let dir = tempfile::tempdir().expect("tmp");
        let path = dir.path().join("osascript");
        write_executable(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
        let program = path.to_string_lossy().into_owned();
        SystemHitTester { program, timeout }.windows_at(&[(1.0, 2.0), (-3.0, 4.0)])
    };
    let wide = Duration::from_secs(10);
    assert_eq!(ask("echo 5 0", wide), Ok(vec![5, 0]));
    // The points follow `--` as `x,y` arguments.
    let args = "[ \"$5 $6 $7\" = '-- 1.00,2.00 -3.00,4.00' ] && echo 1 1";
    assert_eq!(ask(args, wide), Ok(vec![1, 1]));
    for body in [
        "echo 5 0; exit 1",
        "echo 5 x",
        "echo 5 -1",
        "echo 5 NaN",
        "printf '%0200d' 1",
    ] {
        assert!(ask(body, wide).is_err(), "{body}");
    }
    let hung = ask("exec /bin/sleep 30", Duration::from_millis(300));
    assert!(hung.expect_err("timeout").contains("timed out"));
    let missing = SystemHitTester {
        program: "/nonexistent/osascript".into(),
        timeout: wide,
    };
    assert!(missing.windows_at(&[(1.0, 2.0)]).is_err());
}
