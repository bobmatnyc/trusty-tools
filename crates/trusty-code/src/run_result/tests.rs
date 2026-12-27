//! Tests for the run result schema and [`Figure`] (#14139).

use super::*;

/// The reference doc this type copies; the example is its first `json` block.
const REFERENCE: &str = include_str!("../../../../docs/reference/tc-run-result-format.md");

/// The example JSON of the reference doc.
fn example_text() -> &'static str {
    let start = REFERENCE
        .find("```json\n")
        .map(|at| at + "```json\n".len())
        .expect("the reference doc has a json example");
    let len = REFERENCE[start..]
        .find("```")
        .expect("the json example is closed");
    &REFERENCE[start..start + len]
}

fn example_value() -> serde_json::Value {
    serde_json::from_str(example_text()).expect("the example is JSON")
}

/// The example in the reference doc is a valid schema 1 file, and it reads
/// back to the same JSON, so no field of the doc is dropped by the type.
#[test]
fn the_reference_example_parses() {
    let result = RunResult::from_json(example_text()).expect("the example is schema 1");
    assert_eq!(result.run.mode, RunMode::Directed);
    assert_eq!(result.run.work_status, WorkStatus::Running);
    assert_eq!(result.run.accepted, Figure::Unknown);
    assert_eq!(result.run.node.status, Figure::Known(NodeStatus::Active));
    assert_eq!(result.usage.pm.input_tokens, Figure::Known(8100));
    assert_eq!(result.usage.coder.turns, Figure::Unknown);
    let calls = result.calls.clone().known().expect("calls are listed");
    assert_eq!(
        calls[0].signer_model,
        Figure::Known("amazon.ergo-1.0".into())
    );
    assert_eq!(calls[2].role, Figure::Unknown);
    assert_eq!(calls[2].result, Figure::Known(CallResult::Failed));
    assert_eq!(result.teardown.leftover, Figure::Unknown);

    let written = serde_json::to_value(&result).expect("serialize");
    assert_eq!(written, example_value());
}

/// The example's cost figures follow the cost rules: the total is unknown
/// because `model_usd` is, and `known_usd` is the measured part.
#[test]
fn the_example_cost_follows_the_rules() {
    let result = RunResult::from_json(example_text()).expect("the example is schema 1");
    let cost = result.cost;
    assert_eq!(cost.total_usd, cost.derived_total());
    let known = cost.known_usd.known().expect("known_usd is a number");
    assert!((known - cost.derived_known()).abs() < 1e-9, "{cost:?}");
    assert_eq!(cost.cost_basis, CostBasis::Signer);
}

/// Every key of the example is required: renaming any one of them fails the
/// parse, at every depth. This is what makes the doc and the type one format.
#[test]
fn a_renamed_field_is_refused() {
    fn paths(value: &serde_json::Value, at: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    at.push(key.clone());
                    out.push(at.clone());
                    paths(child, at, out);
                    at.pop();
                }
            }
            serde_json::Value::Array(items) => {
                if let Some(first) = items.first() {
                    at.push("0".into());
                    paths(first, at, out);
                    at.pop();
                }
            }
            _ => {}
        }
    }
    let example = example_value();
    let mut all = Vec::new();
    paths(&example, &mut Vec::new(), &mut all);
    assert!(
        all.len() > 60,
        "the walk reached the nested keys: {}",
        all.len()
    );

    for path in all {
        let mut doc = example.clone();
        let (key, parents) = path.split_last().expect("a path has a key");
        let mut node = &mut doc;
        for step in parents {
            node = match step.parse::<usize>() {
                Ok(index) => &mut node[index],
                Err(_) => &mut node[step.as_str()],
            };
        }
        let map = node.as_object_mut().expect("a key lives in an object");
        let value = map.remove(key).expect("the key exists");
        map.insert(format!("{key}_renamed"), value);
        let text = doc.to_string();
        assert!(
            RunResult::from_json(&text).is_err(),
            "renaming {path:?} was accepted"
        );
    }
}

#[test]
fn another_schema_version_is_refused() {
    let mut doc = example_value();
    doc["schema_version"] = serde_json::json!(2);
    let error = RunResult::from_json(&doc.to_string()).expect_err("schema 2 is refused");
    assert!(matches!(error, RunResultError::Version(2)), "{error}");
}

#[test]
fn figure_round_trips_known_and_unknown() {
    let known: Figure<u64> = serde_json::from_str("0").expect("a number");
    assert_eq!(known, Figure::Known(0), "0 is a real zero");
    assert_eq!(serde_json::to_string(&known).expect("json"), "0");

    let unknown: Figure<u64> = serde_json::from_str("\"unknown\"").expect("the marker");
    assert_eq!(unknown, Figure::Unknown);
    assert_eq!(
        serde_json::to_string(&unknown).expect("json"),
        "\"unknown\""
    );

    let text: Figure<String> = serde_json::from_str("\"unknown\"").expect("the marker");
    assert_eq!(
        text,
        Figure::Unknown,
        "a string figure reads the marker as unknown"
    );
    let model: Figure<String> = serde_json::from_str("\"amazon.ergo-1.0\"").expect("a model");
    assert_eq!(model, Figure::Known("amazon.ergo-1.0".to_string()));
}

#[test]
fn figure_refuses_null_and_other_strings() {
    for text in ["null", "\"\"", "\"n/a\"", "\"0\""] {
        assert!(
            serde_json::from_str::<Figure<u64>>(text).is_err(),
            "{text} was read as a figure"
        );
    }
    assert!(serde_json::from_str::<Figure<String>>("null").is_err());
    assert!(serde_json::from_str::<Figure<bool>>("\"yes\"").is_err());
}

#[test]
fn a_total_with_an_unknown_part_is_unknown() {
    assert_eq!(
        Figure::total([Figure::Known(2u64), Figure::Known(3)]),
        Figure::Known(5)
    );
    assert_eq!(
        Figure::total([Figure::Known(2u64), Figure::Unknown]),
        Figure::Unknown
    );
    assert_eq!(
        Figure::known_part([Figure::Known(2u64), Figure::Unknown]),
        2
    );
}
