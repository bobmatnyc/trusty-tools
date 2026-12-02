//! Parity of the `task_tag.py` structured `il` block port with the bundled
//! script (#12471 item b): `_secret_shape`, `find_block`, `parse_block`
//! and `parse_handback`.
//!
//! Expected values were printed by Python 3 running the bundled
//! `task_tag.py` and `dashboard_mask.py` on synthetic inputs:
//! `tests/fixtures/tasks_w3d3/gen_block.py`. Each input is a list of
//! fragments joined here, so no fixture line holds a whole token shape.

use std::path::Path;

use trusty_architect::il::json::Json;
use trusty_architect::tasks::track::mask_shapes::secret_shape;
use trusty_architect::tasks::track::tag_block::{
    Handback, find_block, parse_block, parse_handback,
};

fn fixture() -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tasks_w3d3/block.json");
    Json::parse(&std::fs::read_to_string(p).expect("fixture")).expect("fixture json")
}

fn joined(parts: &Json) -> String {
    parts
        .as_arr()
        .expect("parts")
        .iter()
        .map(|p| p.as_str().expect("part"))
        .collect()
}

fn pair(h: Handback) -> Json {
    let (k, v) = match h {
        Handback::None => ("none", Json::Null),
        Handback::Reject(r) => ("reject", r.into()),
        Handback::Ok(rec) => ("ok", rec),
    };
    Json::Arr(vec![k.into(), v])
}

#[test]
fn tag_block_matches_python() {
    let f = fixture();
    for c in f.arr("shapes") {
        let c = c.as_arr().expect("case");
        let text = joined(&c[0]);
        let got = secret_shape(&text).map_or(Json::Null, Json::from);
        assert_eq!(got, c[1], "shape of {text:?}");
    }
    for c in f.arr("find") {
        let c = c.as_arr().expect("case");
        let text = joined(&c[0]);
        let (start, body, err) = find_block(&text);
        let got = Json::Arr(vec![
            start.map_or(Json::Null, |s| Json::Int(s as i64)),
            body.map_or(Json::Null, |b| {
                Json::Arr(b.into_iter().map(Json::from).collect())
            }),
            err.map_or(Json::Null, Json::from),
        ]);
        assert_eq!(got, c[1], "find_block of {text:?}");
    }
    for c in f.arr("blocks") {
        let c = c.as_arr().expect("case");
        let text = joined(&c[0]);
        assert_eq!(pair(parse_block(&text)), c[1], "parse_block of {text:?}");
    }
    for c in f.arr("handback") {
        let c = c.as_arr().expect("case");
        let text = joined(&c[0]);
        assert_eq!(
            pair(parse_handback(&text)),
            c[1],
            "parse_handback of {text:?}"
        );
    }
}
