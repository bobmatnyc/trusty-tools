//! #12283: the citation rules against the vectors `gen_goldens.py` took from `instructions_verify.py`.

use serde_json::Value;

use super::cite::{normalize, parse_ts, quote_in_turn, quote_sha256, ts_equal};

fn vectors() -> Value {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/instructions/goldens.json");
    let g: Value =
        serde_json::from_str(&std::fs::read_to_string(p).expect("goldens")).expect("json");
    g["vectors"].clone()
}

fn rows<'a>(v: &'a Value, k: &str) -> &'a Vec<Value> {
    v[k].as_array().expect("vector list")
}

fn st(v: &Value) -> &str {
    v.as_str().expect("string")
}

#[test]
fn instructions_vectors_match_python() {
    let v = vectors();
    for r in rows(&v, "normalize") {
        assert_eq!(normalize(st(&r[0])), st(&r[1]), "normalize {r}");
    }
    for r in rows(&v, "quote_in_turn") {
        let got = match quote_in_turn(st(&r[0]), st(&r[1])) {
            Ok(()) => (true, String::new()),
            Err(why) => (false, why),
        };
        assert_eq!(
            got,
            (r[2][0].as_bool().expect("ok"), st(&r[2][1]).to_owned()),
            "quote_in_turn {r}"
        );
    }
    for r in rows(&v, "parse_ts") {
        let want = r[1]
            .as_array()
            .map(|p| (p[0].as_i64().expect("ms"), p[1].as_bool().expect("frac")));
        assert_eq!(parse_ts(st(&r[0])), want, "parse_ts {r}");
    }
    for r in rows(&v, "ts_equal") {
        assert_eq!(
            ts_equal(st(&r[0]), st(&r[1])),
            r[2].as_bool().expect("bool"),
            "ts_equal {r}"
        );
    }
    for r in rows(&v, "sha256") {
        assert_eq!(quote_sha256(st(&r[0])), st(&r[1]), "sha256 {r}");
    }
}
