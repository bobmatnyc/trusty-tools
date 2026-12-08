//! Parity of the `dashboard_build.py` port with the frozen script (#12293).
//!
//! Expected values were printed by Python 3 running the Architect's script
//! on the fetch path over synthetic rows and log lines:
//! `tests/fixtures/tasks_w3d2/gen_build.py`. The gate host's name is "GATE"
//! on both sides.

use std::path::Path;

use trusty_architect::build::{BuildError, BuildRig, build_json};
use trusty_architect::il::json::Json;

fn rig() -> BuildRig {
    BuildRig {
        owner_label: "Owner".into(),
        runner_host: "GATE".into(),
        runner_match: "evo".into(),
    }
}

#[test]
fn dashboard_build_matches_python() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tasks_w3d2/build.json");
    let f = Json::parse(&std::fs::read_to_string(p).expect("fixture")).expect("fixture json");
    let cases = f.as_arr().expect("cases");
    assert!(cases.len() >= 3, "the fixture holds the cases");
    for (k, c) in cases.iter().enumerate() {
        let input = c.get("input").expect("input").dump();
        let got = build_json(&input, &rig()).expect("build");
        assert_eq!(got, c.s("expected"), "case {k}");
    }
    assert!(matches!(build_json("{", &rig()), Err(BuildError::Json(_))));
    assert_eq!(
        build_json("{\"now\": 1.0}", &rig()),
        Err(BuildError::Field("days")),
        "a missing field is an error, never a default"
    );
}
