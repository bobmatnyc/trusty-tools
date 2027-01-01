//! Cross-origin child frames in a `page_read` / `page_find` result (#11301).
//!
//! Why: a read may now carry content from cross-origin child iframes the
//! extension holds host permission for. The broker must still refuse any
//! result field it does not know, and the audit must name the child origins
//! that were read.
//! What: [`framed`] checks a `READ`/`FOUND` result plus the optional
//! `frames` table and `denied_frames` list; [`child_hosts`] lists the URL
//! hosts of the child frames a result read, for the `frames` audit field.
//! [`acted`] (#11808) splits the `frame` an action on a frame-scoped ref ran
//! in off its result, so the op's shape check and the audit both see it.
//! [`text_fields`] checks a read's optional `text_omitted` counts (#14810) and
//! `text_marker` (#14812).
//! Test: `a_result_with_frames_passes_and_an_unknown_field_still_refuses`,
//! `child_hosts_names_each_child_frame_once`,
//! `an_action_result_names_its_frame_or_is_refused` below.

use crate::pages::{self, Shape, Ty};
use crate::pages_url::host;
use crate::pyjson::Json;
use crate::refusal::Refusal;

/// One `frames` entry: the top document is `id` 0.
pub const FRAME: Shape = &[
    ("id", &[Ty::Int]),
    ("origin", &[Ty::Str]),
    ("url", &[Ty::Str]),
    ("document", &[Ty::Str]),
];
/// One `denied_frames` entry; it never carries child content.
pub const DENIED: Shape = &[("origin", &[Ty::Str]), ("reason", &[Ty::Str])];
/// Reason codes a denied frame may carry (`docs/activation-codes.md`).
pub const REASONS: &[&str] = &["no_permission", "opaque", "frame_limit", "navigated"];
/// The worker reports the top frame and at most eight child frames.
pub const MAX_FRAMES: usize = 9;
/// At most this many denied origins.
pub const MAX_DENIED: usize = 20;

fn refused() -> Refusal {
    Refusal::new("BrowserRefused")
}

fn entries(value: Option<&Json>, max: usize) -> Result<&[Json], Refusal> {
    match value {
        Some(Json::Array(items)) if items.len() <= max => Ok(items),
        _ => Err(refused()),
    }
}

/// Why: the frame fields are optional, so an old worker's result still
/// passes byte for byte.
/// What: `value` as `shape` when it has neither frame key; else both keys,
/// each entry exactly [`FRAME`] or [`DENIED`] (a known reason), a first frame
/// with `id` 0, and the rest of `value` exactly `shape`. Anything else is
/// `BrowserRefused`.
/// Test: `a_result_with_frames_passes_and_an_unknown_field_still_refuses`.
pub fn framed(value: &Json, shape: Shape) -> Result<Json, Refusal> {
    let Json::Object(pairs) = value else {
        return Err(refused());
    };
    let is_frame_key = |k: &str| k == "frames" || k == "denied_frames";
    if !pairs.iter().any(|(k, _)| is_frame_key(k)) {
        return pages::shaped(value, shape);
    }
    let rest = Json::Object(
        pairs
            .iter()
            .filter(|(k, _)| !is_frame_key(k))
            .cloned()
            .collect(),
    );
    pages::shaped(&rest, shape)?;
    let frames = entries(value.get("frames"), MAX_FRAMES)?;
    let denied = entries(value.get("denied_frames"), MAX_DENIED)?;
    for frame in frames {
        pages::shaped(frame, FRAME)?;
    }
    if frames.first().and_then(|f| f.get("id")) != Some(&Json::Int(0)) {
        return Err(refused());
    }
    for entry in denied {
        pages::shaped(entry, DENIED)?;
        let reason = entry.get("reason").and_then(Json::as_str);
        if !reason.is_some_and(|r| REASONS.contains(&r)) {
            return Err(refused());
        }
    }
    Ok(value.clone())
}

/// One `text_omitted` entry (#14810).
pub const OMITTED: Shape = &[("kind", &[Ty::Str]), ("count", &[Ty::Int])];
/// The kinds of text a read may say it did not collect (#14810, #14812).
pub const OMITTED_KINDS: &[&str] = &[
    "closed_shadow",
    "hidden_frame",
    "offscreen_text",
    "unplaced_frame",
    "unreadable_frame",
];
/// The length of a `text_marker`, in lowercase hex digits (#14812).
pub const MARKER_LEN: usize = 10;

/// One entry or more, each exactly [`OMITTED`] with a kind of
/// [`OMITTED_KINDS`] named once and a count above 0 (#14810).
fn omitted_ok(list: &Json) -> Result<bool, Refusal> {
    let mut kinds: Vec<&str> = Vec::new();
    for entry in entries(Some(list), OMITTED_KINDS.len())? {
        pages::shaped(entry, OMITTED)?;
        let kind = entry.get("kind").and_then(Json::as_str).unwrap_or_default();
        let counted = matches!(entry.get("count"), Some(Json::Int(n)) if *n > 0);
        if !counted || !OMITTED_KINDS.contains(&kind) || kinds.contains(&kind) {
            return Ok(false);
        }
        kinds.push(kind);
    }
    Ok(!kinds.is_empty())
}

/// Exactly [`MARKER_LEN`] lowercase hex digits, so it holds no page text (#14812).
pub(crate) fn marker_ok(value: &Json) -> bool {
    value.as_str().is_some_and(|m| {
        m.len() == MARKER_LEN && m.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// Why: a read names the text it did not collect (#14810) and the value that
/// starts its real marker lines (#14812); an older extension sends neither,
/// and every other unknown key must still be refused.
/// What: splits the optional `text_omitted` and `text_marker` off a
/// `page_read` result and returns the rest, for [`framed`], and the two
/// fields as sent. A malformed one is `BrowserRefused`. With `read` false
/// nothing is split, so the op's shape check refuses the keys.
/// Test: `a_read_may_count_omitted_text_and_nothing_else`,
/// `a_read_may_name_its_marker_value`.
pub fn text_fields(raw: &Json, read: bool) -> Result<(Json, Vec<(String, Json)>), Refusal> {
    let (true, Json::Object(pairs)) = (read, raw) else {
        return Ok((raw.clone(), Vec::new()));
    };
    let (fields, rest): (Vec<_>, Vec<_>) = pairs
        .iter()
        .cloned()
        .partition(|(k, _)| k == "text_omitted" || k == "text_marker");
    for (key, value) in &fields {
        let ok = match key.as_str() {
            "text_marker" => marker_ok(value),
            _ => omitted_ok(value)?,
        };
        if !ok {
            return Err(refused());
        }
    }
    Ok((Json::Object(rest), fields))
}

/// Why a tab gave no frame (#12440): the `reason` of [`NOT_PAINTED`]. A
/// `page_screenshot` names `timed_out` or `capture_failed` (#14415).
pub const UNPAINTED: &[&str] = &["debugger_busy", "timed_out", "capture_failed"];

/// The refusal of a `page_read` of a hidden tab that could not force a frame
/// (#12440), and of a `page_screenshot` that got no image (#14415).
pub const NOT_PAINTED: &str = "NotPainted";

/// The `next` step of a `page_read`'s [`NOT_PAINTED`] refusal.
pub const PAINT_NEXT: &str = "Call page_read again; the frame may land on a later read. \
If it still refuses, bring the tab to the front with browser_switch, then read";

/// The `next` step of a `page_screenshot` that Chrome refused or answered
/// without an image: [`NOT_PAINTED`] with reason `capture_failed` (#14415).
pub const SHOT_FAILED_NEXT: &str = "The browser is still connected, but Chrome gave no image of \
the tab. Call page_screenshot again; if it still refuses, bring the tab to the front with \
browser_switch, then take the screenshot";

/// The `next` step of a `page_screenshot`'s other [`NOT_PAINTED`] refusals (#14415).
pub const SHOT_NEXT: &str = "The browser is still connected, but the tab gave no image in time. \
Call page_screenshot again; if it still refuses, bring the tab to the front with browser_switch, \
then take the screenshot";

/// Why: a hidden tab that drew no frame may still show a streamed page's
/// loading fallback, so its read must never answer ok (#12440).
/// What: the [`NOT_PAINTED`] refusal of `op` naming `reason` and
/// [`PAINT_NEXT`], or for `page_screenshot` [`SHOT_FAILED_NEXT`] after a
/// `capture_failed` and else [`SHOT_NEXT`] (#14415).
/// Test: `a_screenshot_refusal_names_a_next_step_for_its_reason`.
pub fn not_painted(op: &str, reason: &str) -> Refusal {
    // #14415: "read again" is no remedy for a screenshot.
    let next = match (op, reason) {
        ("page_screenshot", "capture_failed") => SHOT_FAILED_NEXT,
        ("page_screenshot", _) => SHOT_NEXT,
        _ => PAINT_NEXT,
    };
    Refusal::new(NOT_PAINTED)
        .with("reason", reason)
        .with("next", next)
}

/// Why: a worker's [`NOT_PAINTED`] refusal names its `reason`, which
/// `REFUSAL_FIELDS` does not relay, and no `next` step (#12440).
/// What: a [`NOT_PAINTED`] refusal from the worker's reply `observed` is
/// rebuilt by [`not_painted`] for `op` with the reply's `reason` when it is one of
/// [`UNPAINTED`], else with `unknown`; any other refusal passes unchanged.
/// Test: `a_worker_not_painted_refusal_names_its_reason_and_next_step`.
pub fn with_paint_reason(op: &str, refusal: Refusal, observed: &Json) -> Refusal {
    if refusal.code != NOT_PAINTED {
        return refusal;
    }
    let reason = observed.get("reason").and_then(Json::as_str);
    let reason = reason
        .filter(|r| UNPAINTED.contains(r))
        .unwrap_or("unknown");
    let tab = refusal.details.into_iter().filter(|(k, _)| k == "tab");
    let mut out = not_painted(op, reason);
    out.details.splice(0..0, tab);
    out
}

/// Why: an extension older than this broker (trusty-browser 0.13.1 and
/// before) answered a hidden tab's unpainted read ok, with a bare
/// `unpainted` note beside a text that could be the loading fallback, so a
/// caller read the placeholder as the page (#12440).
/// What: when `read` is true and the worker result carries `unpainted`, the
/// read is refused [`NOT_PAINTED`] with that reason (`BrowserRefused` when it
/// is not one of [`UNPAINTED`]), never answered. Any other result passes
/// unchanged; with `read` false the op's shape check refuses the key.
/// Test: `an_unpainted_read_is_refused_never_answered_ok`.
pub fn painted(raw: &Json, read: bool) -> Result<Json, Refusal> {
    let (true, Some(note)) = (read, raw.get("unpainted")) else {
        return Ok(raw.clone());
    };
    match note.as_str().filter(|r| UNPAINTED.contains(r)) {
        Some(reason) => Err(not_painted("page_read", reason)),
        None => Err(refused()),
    }
}

/// One action result's `frame`: the child frame a frame-scoped ref acted in (#11808).
pub const ACTED_IN: Shape = &[("id", &[Ty::Int]), ("origin", &[Ty::Str])];

/// Why: an action on a frame-scoped ref runs in a cross-origin child, and the
/// audit must name that child's origin (#11808); a top-document action's
/// result must stay byte for byte what it was.
/// What: splits the optional `frame` key off a worker action result. A
/// `frame` must be exactly [`ACTED_IN`] with an `id` above 0 and an http(s)
/// `origin` that has a host, else `BrowserRefused`. Returns the rest, for the
/// op's own shape check, and the `frame` value.
/// Test: `an_action_result_names_its_frame_or_is_refused`,
/// `a_frame_action_is_audited_with_the_frame_origin` in `tests/parity_pages.rs`.
pub fn acted(raw: &Json) -> Result<(Json, Option<Json>), Refusal> {
    let Json::Object(pairs) = raw else {
        return Ok((raw.clone(), None));
    };
    let Some(frame) = raw.get("frame") else {
        return Ok((raw.clone(), None));
    };
    if !frame_ok(frame) {
        return Err(refused());
    }
    let rest = pairs.iter().filter(|(k, _)| k != "frame").cloned();
    Ok((Json::Object(rest.collect()), Some(frame.clone())))
}

/// True when `frame` is exactly [`ACTED_IN`] with an `id` above 0 and an
/// http(s) `origin` that has a host (#11808).
pub fn frame_ok(frame: &Json) -> bool {
    let id_ok = matches!(frame.get("id"), Some(Json::Int(id)) if *id > 0);
    let origin = frame.get("origin").and_then(Json::as_str);
    let web = origin.is_some_and(|o| o.starts_with("https://") || o.starts_with("http://"));
    pages::shaped(frame, ACTED_IN).is_ok() && id_ok && web && matches!(host(origin), Ok(Some(_)))
}

/// The child host a refused frame action names in its `frame` detail, for
/// the refusal's `frames` audit field (#11808); `None` without one.
pub fn refusal_hosts(details: &[(String, Json)]) -> Option<Json> {
    let (_, frame) = details.iter().find(|(k, _)| k == "frame")?;
    child_hosts(&Json::object([("frame", frame.clone())]))
}

/// The URL hosts of the child frames a result touched, each once, in table
/// order: the `frames` entries (`id` other than 0) of a read, or (#11808) the
/// one `frame` an action ran in; `None` when there is none.
pub fn child_hosts(result: &Json) -> Option<Json> {
    if let Some(frame) = result.get("frame") {
        let origin = frame.get("origin").and_then(Json::as_str);
        let h = host(origin).ok().flatten()?;
        return Some(Json::Array(vec![Json::from(h)]));
    }
    let Some(Json::Array(frames)) = result.get("frames") else {
        return None;
    };
    let mut hosts: Vec<Json> = Vec::new();
    for frame in frames {
        if frame.get("id") == Some(&Json::Int(0)) {
            continue;
        }
        let origin = frame.get("origin").and_then(Json::as_str);
        if let Ok(Some(h)) = host(origin) {
            let h = Json::from(h);
            if !hosts.contains(&h) {
                hosts.push(h);
            }
        }
    }
    (!hosts.is_empty()).then_some(Json::Array(hosts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Json {
        Json::parse(text.as_bytes()).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    const READ: &str = r#""document":"D","origin":"https://a.test","url":"https://a.test/","title":"T","text":"","elements":[{"ref":"1.0","frame":0},{"ref":"7:2.0","frame":7}],"truncated":false"#;
    const FRAMES: &str = r#""frames":[{"id":0,"origin":"https://a.test","url":"https://a.test/","document":"D"},{"id":7,"origin":"https://b.test:8443","url":"https://b.test:8443/child","document":"C"}]"#;

    #[test]
    fn a_result_with_frames_passes_and_an_unknown_field_still_refuses() {
        let denied = r#""denied_frames":[{"origin":"https://c.test","reason":"no_permission"}]"#;
        let ok = [
            format!("{{{READ}}}"),
            format!("{{{READ},{FRAMES},{denied}}}"),
            format!(r#"{{{READ},{FRAMES},"denied_frames":[]}}"#),
        ];
        for text in &ok {
            assert!(framed(&parse(text), pages::READ).is_ok(), "{text}");
        }
        let bad = [
            format!(r#"{{{READ},"extra":1}}"#),
            format!(r#"{{{READ},{FRAMES},{denied},"extra":1}}"#),
            format!("{{{READ},{FRAMES}}}"),
            format!("{{{READ},{denied}}}"),
            format!(
                r#"{{{READ},{FRAMES},"denied_frames":[{{"origin":"https://c.test","reason":"why"}}]}}"#
            ),
            format!(
                r#"{{{READ},{FRAMES},"denied_frames":[{{"origin":"https://c.test","reason":"opaque","text":"x"}}]}}"#
            ),
            format!(
                r#"{{{READ},"frames":[{{"id":7,"origin":"o","url":"u","document":"C"}}],"denied_frames":[]}}"#
            ),
            format!(
                r#"{{{READ},"frames":[{{"id":0,"origin":"o","url":"u","document":"C","text":"x"}}],"denied_frames":[]}}"#
            ),
        ];
        for text in &bad {
            assert!(framed(&parse(text), pages::READ).is_err(), "{text}");
        }
        let found = r#"{"document":"D","origin":"https://a.test","matches":[],"truncated":false,"frames":[{"id":0,"origin":"o","url":"u","document":"D"}],"denied_frames":[]}"#;
        assert!(framed(&parse(found), pages::FOUND).is_ok());
    }

    // #14810: an older extension's read has no `text_omitted`; a newer one's is checked entry by entry.
    #[test]
    fn a_read_may_count_omitted_text_and_nothing_else() {
        let old = parse(&format!("{{{READ}}}"));
        assert_eq!(text_fields(&old, true), Ok((old.clone(), Vec::new())));
        let list = r#"[{"kind":"closed_shadow","count":2},{"kind":"offscreen_text","count":1}]"#;
        let new = parse(&format!(r#"{{{READ},"text_omitted":{list}}}"#));
        let fields = vec![("text_omitted".to_string(), parse(list))];
        assert_eq!(text_fields(&new, true), Ok((old, fields)));
        // page_find carries no text, so its shape check still refuses the key.
        let (kept, none) = text_fields(&new, false).expect("unsplit");
        assert!(none.is_empty() && framed(&kept, pages::READ).is_err());
        for bad in [
            "[]",
            "null",
            "{}",
            r#"[{"kind":"canvas","count":1}]"#,
            r#"[{"kind":"hidden_frame","count":0}]"#,
            r#"[{"kind":"hidden_frame","count":-1}]"#,
            r#"[{"kind":"hidden_frame","count":"1"}]"#,
            r#"[{"kind":"hidden_frame"}]"#,
            r#"[{"kind":"hidden_frame","count":1,"text":"x"}]"#,
            r#"[{"kind":"hidden_frame","count":1},{"kind":"hidden_frame","count":1}]"#,
        ] {
            let raw = parse(&format!(r#"{{{READ},"text_omitted":{bad}}}"#));
            assert!(text_fields(&raw, true).is_err(), "{bad}");
        }
        let extra = parse(&format!(r#"{{{READ},"text_omitted":{list},"extra":1}}"#));
        let (rest, _) = text_fields(&extra, true).expect("split");
        assert!(framed(&rest, pages::READ).is_err());
    }

    // #14812: the marker value is ten lowercase hex digits, so no page text fits in the field.
    #[test]
    fn a_read_may_name_its_marker_value() {
        let with = |value: &str| parse(&format!(r#"{{{READ},"text_marker":{value}}}"#));
        let (rest, fields) = text_fields(&with(r#""0123abcdef""#), true).expect("split");
        assert!(framed(&rest, pages::READ).is_ok());
        assert_eq!(
            fields,
            [("text_marker".to_string(), Json::from("0123abcdef"))]
        );
        for bad in [
            "\"\"",
            "null",
            "1234567890",
            r#""0123ABCDEF""#,
            r#""0123abcde""#,
            r#""0123abcdef0""#,
            r#""0123 bcdef""#,
        ] {
            assert!(text_fields(&with(bad), true).is_err(), "{bad}");
        }
    }

    #[test]
    fn child_hosts_names_each_child_frame_once() {
        let twice = r#"{"id":9,"origin":"https://b.test:8443","url":"u","document":"E"}"#;
        let text = format!(r#"{{{READ},"frames":[{FRAMES_INNER},{twice}],"denied_frames":[]}}"#);
        assert_eq!(
            child_hosts(&parse(&text)),
            Some(Json::Array(vec![Json::from("b.test")]))
        );
        assert_eq!(child_hosts(&parse(&format!("{{{READ}}}"))), None);
    }

    // #12440: an older extension's ok read with an `unpainted` note is refused, never answered ok.
    #[test]
    fn an_unpainted_read_is_refused_never_answered_ok() {
        let plain = parse(&format!("{{{READ}}}"));
        assert_eq!(painted(&plain, true).ok(), Some(plain.clone()));
        for reason in UNPAINTED {
            let noted = parse(&format!(r#"{{{READ},"unpainted":"{reason}"}}"#));
            let refusal = painted(&noted, true).expect_err(reason);
            assert_eq!(refusal, not_painted("page_read", reason));
            let reply = refusal.response().dumps(false).expect("dumps");
            assert!(!reply.contains("Admin"), "{reply}");
        }
        for bad in [r#""why""#, "1", "null"] {
            let text = format!(r#"{{{READ},"unpainted":{bad}}}"#);
            assert_eq!(painted(&parse(&text), true), Err(refused()), "{text}");
        }
        let noted = parse(&format!(r#"{{{READ},"unpainted":"timed_out"}}"#));
        let kept = painted(&noted, false).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(kept, noted);
        assert!(framed(&kept, pages::READ).is_err());
    }

    // #12440: the worker's NotPainted names a known reason, the tab and the next step.
    #[test]
    fn a_worker_not_painted_refusal_names_its_reason_and_next_step() {
        let worker = Refusal::new(NOT_PAINTED).with("tab", 7_i64);
        let reply = parse(r#"{"ok":false,"error":"NotPainted","tab":7,"reason":"timed_out"}"#);
        let out = with_paint_reason("page_read", worker.clone(), &reply);
        assert_eq!(
            out.response().dumps(false).expect("dumps"),
            format!(
                r#"{{"ok":false,"error":"NotPainted","tab":7,"reason":"timed_out","next":"{PAINT_NEXT}"}}"#
            )
        );
        let odd = parse(r#"{"ok":false,"error":"NotPainted","tab":7,"reason":"https://x.test/"}"#);
        let out = with_paint_reason("page_read", worker, &odd);
        assert_eq!(
            out.details[1],
            ("reason".to_string(), Json::from("unknown"))
        );
        let other = Refusal::new("StaleElement").with("tab", 7_i64);
        assert_eq!(with_paint_reason("page_read", other.clone(), &odd), other);
    }

    // #14415: a capture Chrome refused is not told as a slow one, and neither is told to read again.
    #[test]
    fn a_screenshot_refusal_names_a_next_step_for_its_reason() {
        for (reason, next) in [
            ("timed_out", SHOT_NEXT),
            ("capture_failed", SHOT_FAILED_NEXT),
        ] {
            let worker = Refusal::new(NOT_PAINTED).with("tab", 7_i64);
            let reply = parse(&format!(
                r#"{{"ok":false,"error":"NotPainted","tab":7,"reason":"{reason}"}}"#
            ));
            let out = with_paint_reason("page_screenshot", worker, &reply);
            assert_eq!(
                out.response().dumps(false).expect("dumps"),
                format!(
                    r#"{{"ok":false,"error":"NotPainted","tab":7,"reason":"{reason}","next":"{next}"}}"#
                )
            );
        }
        assert!(!SHOT_FAILED_NEXT.contains("in time"));
    }

    // #11808: a frame action's result keeps its op shape and names one child.
    #[test]
    fn an_action_result_names_its_frame_or_is_refused() {
        let top = parse(r#"{"document":"D"}"#);
        assert_eq!(acted(&top).ok(), Some((top.clone(), None)));
        let framed = parse(r#"{"document":"D","frame":{"id":7,"origin":"https://b.test:8443"}}"#);
        let (rest, frame) = acted(&framed).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(rest, top);
        let frame = frame.unwrap_or(Json::Null);
        assert_eq!(frame.get("id"), Some(&Json::Int(7)));
        assert_eq!(
            child_hosts(&framed),
            Some(Json::Array(vec![Json::from("b.test")]))
        );
        let bad = [
            r#"{"document":"D","frame":{"id":0,"origin":"https://b.test"}}"#,
            r#"{"document":"D","frame":{"id":7,"origin":"null"}}"#,
            r#"{"document":"D","frame":{"id":7,"origin":"chrome-extension://x"}}"#,
            r#"{"document":"D","frame":{"id":7}}"#,
            r#"{"document":"D","frame":{"id":7,"origin":"https://b.test","text":"x"}}"#,
            r#"{"document":"D","frame":7}"#,
        ];
        for text in bad {
            assert!(acted(&parse(text)).is_err(), "{text}");
        }
    }

    const FRAMES_INNER: &str = r#"{"id":0,"origin":"https://a.test","url":"https://a.test/","document":"D"},{"id":7,"origin":"https://b.test:8443","url":"https://b.test:8443/child","document":"C"}"#;
}
