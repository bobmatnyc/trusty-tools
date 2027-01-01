//! #14516: the IL body checker against the cases it shares with `il_event.py`.

use serde_json::{Map, Value, json};

use super::il_body::{MAX_BODY, MAX_VALUE, Trusted, bind, check, own_task, render};

/// The shared cases, a066a98fd3f4 of the staged checker (121 cases).
const CASES: &str = include_str!("../../tests/fixtures/il_event/cases.json");

/// The answer as the case file writes it.
fn answer(got: Result<Vec<(String, String)>, super::il_body::Refusal>, bound: bool) -> Value {
    match got {
        Ok(fields) => {
            let map: Map<String, Value> = fields.into_iter().map(|(k, v)| (k, json!(v))).collect();
            json!({"bound": bound, "fields": map})
        }
        Err(r) => json!({"code": r.code, "field": r.field, "line": r.line}),
    }
}

#[test]
fn the_shared_cases_give_the_verdicts_of_the_python_checker() {
    let data: Value = serde_json::from_str(CASES).unwrap();
    assert_eq!(data["version"], 1);
    assert_eq!(
        data["limits"],
        json!({"body": MAX_BODY, "value": MAX_VALUE})
    );
    let cases = data["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 121);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let body = case["body"].as_str().unwrap();
        let (trusted, bound) = match case["task"].as_str() {
            Some(task) => (Trusted::Task(task), true),
            None => (Trusted::Unbound, false),
        };
        assert_eq!(
            answer(check(body, trusted), bound),
            case["expect"],
            "{name}"
        );
    }
}

#[test]
fn a_bound_body_is_rendered_one_field_a_line() {
    let body = "\r\n type: result\r\ntask: zz-T0x@0101\ndone:  merged \nevidence: log\n\n";
    let fields = bind(body, "zz-T0x@0101").unwrap();
    assert_eq!(
        render(&fields),
        "type: result\ntask: zz-T0x@0101\ndone: merged\nevidence: log"
    );
    assert_eq!(own_task(body).as_deref(), Some("zz-T0x@0101"));
    assert_eq!(own_task("Merged, see the log."), None);
}

/// The sender binds a task that `check_task_id` admitted, a dashboard id too.
#[test]
fn a_dashboard_task_binds_a_body() {
    let body = "type: progress\ntask: T93\ndone: half";
    assert!(bind(body, "T93").is_ok());
    assert_eq!(
        check(body, Trusted::Task("T93")).unwrap_err().code,
        "bad_trusted_task"
    );
    assert_eq!(bind(body, "T94").unwrap_err().code, "wrong_task");
}
