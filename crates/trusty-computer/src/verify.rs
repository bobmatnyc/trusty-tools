//! The `verify_state` predicate check: the broker's own argument gate and reply check (#13167).
//!
//! Why: cua-driver 0.23.2 runs a `verify_state` call that carries unknown keys
//! or out-of-range values, so its published schema is no gate; and an agent
//! acts on `satisfied`, so a reply the broker cannot read must never pass as one.
//! What: [`verify_args`] is the FILTER check of the `verify_state` row. It
//! admits only [`ARG_KEYS`], each in the driver's range (`VerifyStateInput`
//! at the pin), and every predicate key and type; anything else, with
//! `include_screenshot` and `session`, is `bad_args`. The pid is checked by
//! `pid_in_scope` and the window by the call pipeline's grant-window gate.
//! [`report`] replaces the driver result with `status`, `stable`, `samples`,
//! `elapsed_ms` and each predicate's `index`, `status` and `unknown_reason`.
//! It drops `observed_json`, which carries element labels and values the read
//! redaction would remove (the menu bar too). A result that is not a
//! well-formed `VerifyStateOutput` for the call's predicates is an error.
//! The driver matches selectors against the whole AX list, menu bar included,
//! which `computer_read` strips; so every selector names a `role`, and
//! [`menu_roles`] refuses a menu role unless the grant names `invoke_menu`.
//! Test: `tests/verify.rs`.

use serde_json::{Map, Value, json};

use crate::menu::MAX_LABEL_CHARS;
use crate::policy::{MAX_TEXT_CHARS, PolicyError, Scope};

/// The driver tool `computer_verify` maps to.
pub const DRIVER_TOOL: &str = "verify_state";
/// The only keys a `verify_state` call may name.
pub const ARG_KEYS: [&str; 5] = ["pid", "window_id", "expect", "timeout_ms", "stable_samples"];
/// Predicates per call, combined with AND.
pub const MAX_PREDICATES: usize = 8;
/// The driver's longest wait, in milliseconds.
pub const MAX_TIMEOUT_MS: u64 = 10_000;
/// The most consecutive satisfied samples a call may ask for.
pub const MAX_STABLE_SAMPLES: u64 = 5;
/// The largest `bounds.tolerance_px`.
pub const MAX_TOLERANCE_PX: f64 = 100.0;
/// The three outcomes, overall and per predicate.
pub const STATUSES: [&str; 3] = ["satisfied", "unsatisfied", "unknown"];
/// The driver's `UnknownReason` values at the pin.
pub const UNKNOWN_REASONS: [&str; 7] = [
    "invalid_predicate",
    "unsupported_predicate",
    "untrusted_source",
    "multi_match",
    "target_missing",
    "observation_unavailable",
    "stability_unproven",
];
/// The refusal code of a driver reply that is not a well-formed outcome.
pub const MALFORMED: &str = "verify_reply_malformed";
/// The driver's `stable_samples` when a call names none.
pub const DEFAULT_STABLE_SAMPLES: u64 = 2;
/// Roles of the menu-bar subtree, in [`normalized_role`] form.
pub const MENU_ROLES: [&str; 4] = ["menubar", "menubaritem", "menu", "menuitem"];
/// The grant name that lets a selector name a menu role.
pub const MENU_GRANT: &str = "invoke_menu";

/// `role` as cua-driver 0.23.2 compares it: ASCII alphanumerics, lower case,
/// one leading `ax` removed, `pushbutton` read as `button`, `pagetab` and
/// `tabitem` as `tab` (`expectation.rs` `normalized_role` at the pin).
/// Test: `menu_roles_refused_without_invoke_menu`.
pub fn normalized_role(role: &str) -> String {
    let n: String = role
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let n = n.strip_prefix("ax").unwrap_or(&n);
    match n {
        "pushbutton" => "button".to_owned(),
        "pagetab" | "tabitem" => "tab".to_owned(),
        _ => n.to_owned(),
    }
}

fn bad(detail: impl Into<String>) -> PolicyError {
    PolicyError {
        code: "bad_args",
        detail: detail.into(),
    }
}

fn only(obj: &Map<String, Value>, allowed: &[&str], at: &str) -> Result<(), PolicyError> {
    match obj.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(bad(format!("{at} takes no key {k}"))),
        None => Ok(()),
    }
}

fn object<'a>(v: Option<&'a Value>, at: &str) -> Result<&'a Map<String, Value>, PolicyError> {
    v.and_then(Value::as_object)
        .ok_or_else(|| bad(format!("{at} must be an object")))
}

fn boolean(obj: &Map<String, Value>, key: &str, at: &str) -> Result<(), PolicyError> {
    match obj.get(key) {
        Some(v) if !v.is_boolean() => Err(bad(format!("{at}.{key} must be a boolean"))),
        _ => Ok(()),
    }
}

fn uint_in(
    args: &Map<String, Value>,
    key: &str,
    lo: u64,
    hi: u64,
) -> Result<Option<u64>, PolicyError> {
    match args.get(key) {
        None => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if (lo..=hi).contains(&n) => Ok(Some(n)),
            _ => Err(bad(format!("{key} must be an integer from {lo} to {hi}"))),
        },
    }
}

/// A selector field: a string with a non-blank character, at most [`MAX_LABEL_CHARS`].
fn selector_text(sel: &Map<String, Value>, key: &str, at: &str) -> Result<(), PolicyError> {
    match sel.get(key) {
        None => Ok(()),
        Some(Value::String(s)) if !s.trim().is_empty() && s.chars().count() <= MAX_LABEL_CHARS => {
            Ok(())
        }
        Some(_) => Err(bad(format!(
            "{at}.{key} must be a non-blank string of at most {MAX_LABEL_CHARS} characters"
        ))),
    }
}

fn window(p: &Map<String, Value>, at: &str) -> Result<(), PolicyError> {
    only(p, &["exists", "bounds"], at)?;
    if p.is_empty() {
        return Err(bad(format!("{at} needs exists or bounds")));
    }
    boolean(p, "exists", at)?;
    if p.contains_key("bounds") {
        let at = format!("{at}.bounds");
        let b = object(p.get("bounds"), &at)?;
        only(b, &["x", "y", "width", "height", "tolerance_px"], &at)?;
        if let Some(k) = ["x", "y", "width", "height"]
            .into_iter()
            .find(|k| !b.get(*k).is_some_and(Value::is_number))
        {
            return Err(bad(format!("{at}.{k} must be a number")));
        }
        let tolerance = b.get("tolerance_px").map(Value::as_f64);
        if tolerance.is_some_and(|t| !t.is_some_and(|t| (0.0..=MAX_TOLERANCE_PX).contains(&t))) {
            return Err(bad(format!(
                "{at}.tolerance_px must be a number from 0 to {MAX_TOLERANCE_PX}"
            )));
        }
    }
    Ok(())
}

fn element(p: &Map<String, Value>, at: &str) -> Result<(), PolicyError> {
    only(
        p,
        &["selector", "exists", "value_equals", "enabled", "selected"],
        at,
    )?;
    let sat = format!("{at}.selector");
    let sel = object(p.get("selector"), &sat)?;
    only(sel, &["role", "label_contains"], &sat)?;
    // #13167: a role keeps a selector off elements of another kind (the menu bar).
    if !sel.contains_key("role") {
        return Err(bad(format!("{sat} needs a role")));
    }
    selector_text(sel, "role", &sat)?;
    selector_text(sel, "label_contains", &sat)?;
    if p.get("exists").is_some_and(|v| *v != json!(true)) {
        // The driver's element walk is not exhaustive, so absence cannot be proven.
        return Err(bad(format!("{at}.exists may only be true")));
    }
    match p.get("value_equals") {
        None => {}
        Some(Value::String(s)) if s.chars().count() <= MAX_TEXT_CHARS => {}
        Some(_) => {
            return Err(bad(format!(
                "{at}.value_equals must be a string of at most {MAX_TEXT_CHARS} characters"
            )));
        }
    }
    boolean(p, "enabled", at)?;
    boolean(p, "selected", at)
}

fn predicate(p: &Value, index: usize) -> Result<(), PolicyError> {
    let at = format!("expect[{index}]");
    let p = object(Some(p), &at)?;
    only(p, &["window", "element"], &at)?;
    match (p.get("window"), p.get("element")) {
        (Some(w), None) => window(
            object(Some(w), &format!("{at}.window"))?,
            &format!("{at}.window"),
        ),
        (None, Some(e)) => element(
            object(Some(e), &format!("{at}.element"))?,
            &format!("{at}.element"),
        ),
        _ => Err(bad(format!(
            "{at} must name exactly one of window or element"
        ))),
    }
}

/// FILTER check of `verify_state`: the driver's input schema, enforced by the broker.
///
/// Why: the driver runs calls its schema forbids, so the broker is the gate (#13167).
/// What: only [`ARG_KEYS`]; an integer `window_id`; `expect` 1 to
/// [`MAX_PREDICATES`] predicates, each exactly one of `window` {`exists`
/// bool, `bounds` {`x`, `y`, `width`, `height` numbers, `tolerance_px` 0 to
/// [`MAX_TOLERANCE_PX`]}} or `element` {`selector` {`role`, `label_contains`,
/// `role` required, both non-blank}, `exists` true only, `value_equals` string,
/// `enabled` and `selected` bool}; `timeout_ms` 0 to [`MAX_TIMEOUT_MS`];
/// `stable_samples` 1 to [`MAX_STABLE_SAMPLES`], and 1 when `timeout_ms` is 0.
/// Anything else is `bad_args`.
/// Test: `verify_args_refuse_each_bad_shape`, `verify_args_admit_each_good_shape`.
pub fn verify_args(args: &Map<String, Value>, _: &Scope) -> Result<(), PolicyError> {
    only(args, &ARG_KEYS, DRIVER_TOOL)?;
    if !args.get("window_id").is_some_and(|w| w.as_u64().is_some()) {
        return Err(bad("window_id must be an integer"));
    }
    let expect = args
        .get("expect")
        .and_then(Value::as_array)
        .filter(|e| (1..=MAX_PREDICATES).contains(&e.len()))
        .ok_or_else(|| {
            bad(format!(
                "expect must be an array of 1 to {MAX_PREDICATES} predicates"
            ))
        })?;
    for (index, p) in expect.iter().enumerate() {
        predicate(p, index)?;
    }
    let timeout = uint_in(args, "timeout_ms", 0, MAX_TIMEOUT_MS)?;
    let samples = uint_in(args, "stable_samples", 1, MAX_STABLE_SAMPLES)?;
    if timeout == Some(0) && samples.is_some_and(|s| s > 1) {
        return Err(bad(
            "timeout_ms 0 takes one sample; stable_samples must be 1",
        ));
    }
    Ok(())
}

/// Refuse an element selector naming a menu role (#13167).
///
/// Why: `computer_read` strips the menu bar, but the driver's matcher does
/// not, so a menu-role selector would answer questions about elements (Recent
/// Items titles) the agent was never shown. A grant naming [`MENU_GRANT`]
/// already lists the menu paths, so it may ask.
/// What: `bad_args` when any `expect[i].element.selector.role` normalises to
/// one of [`MENU_ROLES`]. The call pipeline runs it when the grant lacks
/// [`MENU_GRANT`], after [`verify_args`].
/// Test: `menu_roles_refused_without_invoke_menu`, `menu_role_verify_allowed_with_invoke_menu`.
pub fn menu_roles(args: &Map<String, Value>) -> Result<(), PolicyError> {
    let expect = args.get("expect").and_then(Value::as_array);
    for (i, p) in expect.into_iter().flatten().enumerate() {
        let role = p.pointer("/element/selector/role").and_then(Value::as_str);
        if role.is_some_and(|r| MENU_ROLES.contains(&normalized_role(r).as_str())) {
            return Err(bad(format!(
                "expect[{i}] names a menu role; the grant does not name {MENU_GRANT}"
            )));
        }
    }
    Ok(())
}

/// The consecutive satisfied samples a call [`verify_args`] admitted asks for.
///
/// What: 1 when `timeout_ms` is 0, else `stable_samples`, else
/// [`DEFAULT_STABLE_SAMPLES`], as the driver computes it.
/// Test: `report_refuses_each_malformed_reply`.
pub fn requested_samples(args: &Map<String, Value>) -> u64 {
    if args.get("timeout_ms").and_then(Value::as_u64) == Some(0) {
        return 1;
    }
    args.get("stable_samples")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_STABLE_SAMPLES)
}

/// The number of predicates of a call [`verify_args`] admitted.
pub fn predicate_count(args: &Map<String, Value>) -> usize {
    args.get("expect")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

fn status_of(v: Option<&Value>, at: &str) -> Result<&'static str, String> {
    v.and_then(Value::as_str)
        .and_then(|s| STATUSES.into_iter().find(|t| *t == s))
        .ok_or_else(|| format!("{at} is not satisfied, unsatisfied or unknown"))
}

fn count(sc: &Map<String, Value>, key: &str) -> Result<u64, String> {
    sc.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{key} is not a non-negative integer"))
}

/// The agent's answer from a `verify_state` result for `predicates` predicates
/// that asked for `stable_samples` consecutive satisfied samples.
///
/// What: reads `structuredContent`; each outcome's `index` must be its
/// position, its `status` one of [`STATUSES`]; its `unknown_reason` must be
/// null for `satisfied` and `unsatisfied` and one of [`UNKNOWN_REASONS`] for
/// `unknown`, as the driver pairs them. The overall `status` must be the
/// driver's aggregate (any unsatisfied, else any unknown, else satisfied),
/// and a satisfied one must be `stable` after at least `stable_samples` samples.
/// Postcondition: `Ok` carries `status: satisfied` only when every predicate
/// outcome said satisfied; no image part and no `observed_json` is kept.
/// Test: `report_passes_each_status_through`, `report_refuses_each_malformed_reply`.
pub fn report(result: &Value, predicates: usize, stable_samples: u64) -> Result<Value, String> {
    let sc = result
        .get("structuredContent")
        .and_then(Value::as_object)
        .ok_or("the reply has no structured part")?;
    let status = status_of(sc.get("status"), "status")?;
    let stable = sc
        .get("stable")
        .and_then(Value::as_bool)
        .ok_or("stable is not a boolean")?;
    let (samples, elapsed) = (count(sc, "samples")?, count(sc, "elapsed_ms")?);
    let list = sc
        .get("predicates")
        .and_then(Value::as_array)
        .ok_or("predicates is not an array")?;
    if list.len() != predicates {
        return Err(format!(
            "{} outcomes for {predicates} predicates",
            list.len()
        ));
    }
    let mut outcomes = Vec::with_capacity(list.len());
    let mut seen = Vec::with_capacity(list.len());
    for (i, p) in list.iter().enumerate() {
        if p.get("index").and_then(Value::as_u64) != Some(i as u64) {
            return Err(format!("outcome {i} has another index"));
        }
        let st = status_of(p.get("status"), &format!("predicates[{i}].status"))?;
        // #13167: the driver gives a reason to unknown, and only to unknown.
        let reason = match (st, p.get("unknown_reason")) {
            ("satisfied" | "unsatisfied", Some(Value::Null)) => Value::Null,
            ("unknown", Some(Value::String(r))) if UNKNOWN_REASONS.contains(&r.as_str()) => {
                json!(r)
            }
            _ => {
                return Err(format!(
                    "predicates[{i}]: {st} with this unknown_reason is not a driver outcome"
                ));
            }
        };
        seen.push(st);
        outcomes.push(json!({"index": i, "status": st, "unknown_reason": reason}));
    }
    let want = ["unsatisfied", "unknown"]
        .into_iter()
        .find(|s| seen.contains(s))
        .unwrap_or("satisfied");
    if status != want {
        return Err(format!(
            "status {status} disagrees with its predicates ({want})"
        ));
    }
    if status == "satisfied" && !(stable && samples >= stable_samples.max(1)) {
        return Err(format!(
            "satisfied after {samples} sample(s); {stable_samples} stable sample(s) were asked for"
        ));
    }
    let sc = json!({"status": status, "stable": stable, "samples": samples,
        "elapsed_ms": elapsed, "predicates": outcomes});
    debug_assert!(status != "satisfied" || seen.iter().all(|s| *s == "satisfied"));
    Ok(json!({"content": [{"type": "text", "text": sc.to_string()}], "structuredContent": sc}))
}
