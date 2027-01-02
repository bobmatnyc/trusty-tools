//! Formatted paste with clipboard restore (issue #13165): the argument checks,
//! the grant flag, the `cmd+v` key sent to the granted window, the prior
//! clipboard restored on success and on every failure, and the action count.
//!
//! #14056: a paste is ok only when its text is seen in the window afterwards;
//! a background app takes plain text through the AX insert and refuses RTF.
//!
//! Every case runs over the real sockets on the fake daemon and a fake
//! pasteboard (`common::rig`); nothing touches the user's clipboard.

mod common;

use std::sync::atomic::Ordering;

use common::rig::{Rig, WINDOW, consent, grant_req, pid};
use serde_json::{Value, json};
use trusty_computer::paste::{GRANT_FLAG, NOT_FRONT, PASTE_TOOL};
use trusty_computer::paste_confirm::rtf_text;
use trusty_computer::window_order::WindowRecord;

const PRIOR: &str = "the user's own copy";
const RTF: &str = "{\\rtf1\\ansi {\\b bold} text}";

fn rig() -> Rig {
    let rig = Rig::with(&[GRANT_FLAG], WINDOW);
    rig.pasteboard.set(PRIOR.as_bytes());
    front(&rig);
    rig
}

fn paste(rig: &mut Rig, rid: &str, args: Value) -> Value {
    rig.call(PASTE_TOOL, rid, args)
}

fn text(t: &str) -> Value {
    json!({"pid": pid(), "window_id": WINDOW, "text": t})
}

/// RTF as TextEdit writes it (`textutil -convert rtf`, macOS 26).
const TEXTEDIT_RTF: &str = "{\\rtf1\\ansi\\ansicpg1252\\cocoartf2870\n\\cocoatextscaling0\\cocoaplatform0\
{\\fonttbl\\f0\\fswiss\\fcharset0 Helvetica-Light;}\n{\\colortbl;\\red255\\green255\\blue255;}\n\
{\\*\\expandedcolortbl;;}\n\\pard\\tx560\\tx1120\\pardirnatural\\partightenfactor0\n\n\
\\f0\\fs24 \\cf0 hello {\\b bold}}";

/// A window of the rig's pid; `window_id` first among the app's windows.
fn win(window_id: u64, owner: u32) -> WindowRecord {
    WindowRecord {
        window_id,
        pid: owner,
        layer: 0,
        x: 0.0,
        y: 0.0,
        width: 400.0,
        height: 300.0,
    }
}

/// The granted window is its app's front window.
fn front(rig: &Rig) {
    rig.windows.set(Ok(vec![win(WINDOW, pid())]));
}

/// #14056: the granted window holds an empty focused text area; a `cmd+v` inserts `pasted`.
fn lands(rig: &Rig, pasted: &str) {
    rig.daemon(|d| d.text_area("", Some(pasted)));
}

/// #14056: another app's window is frontmost; the granted window is its app's front one.
fn background(rig: &Rig) {
    rig.windows
        .set(Ok(vec![win(7, pid() + 1), win(WINDOW, pid())]));
}

/// The arguments of every call to `tool` the daemon received.
fn calls_to(rig: &Rig, tool: &str) -> Vec<Value> {
    rig.daemon(|d| d.calls())
        .into_iter()
        .filter(|(name, _)| name == tool)
        .map(|(_, args)| args)
        .collect()
}

/// The `press_key` arguments the daemon received.
fn keys_sent(rig: &Rig) -> Vec<Value> {
    rig.daemon(|d| d.calls())
        .into_iter()
        .filter(|(name, _)| name == "press_key")
        .map(|(_, args)| args)
        .collect()
}

fn done_line(rig: &Rig) -> Value {
    rig.audit()
        .into_iter()
        .rev()
        .find(|l| l["phase"] == "done")
        .expect("a done line")
}

#[test]
fn plain_paste_sends_cmd_v_and_restores_the_prior_clipboard() {
    let mut rig = rig();
    rig.snap("s1");
    lands(&rig, "hello pasted");
    let reply = paste(&mut rig, "p1", text("hello pasted"));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["confirmation"]["confirmed"], true, "{reply}");
    assert_eq!(reply["confirmation"]["method"], "text_readback", "{reply}");
    // The text was on the clipboard for the key, then the prior copy came back.
    assert_eq!(rig.pasteboard.written(), ["hello pasted", PRIOR]);
    assert_eq!(rig.pasteboard.get(), PRIOR.as_bytes());
    let sent = keys_sent(&rig);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["key"], "v");
    assert_eq!(sent[0]["modifiers"], json!(["cmd"]));
    assert_eq!(sent[0]["pid"], json!(pid()));
    assert_eq!(sent[0]["window_id"], json!(WINDOW));
    let line = done_line(&rig);
    assert_eq!(line["clipboard_restored"], true, "{line}");
    assert_eq!(line["paste_format"], "plain");
    assert_eq!(line["paste_route"], "cmd_v", "{line}");
    let audit = std::fs::read_to_string(rig.audit_path()).expect("audit");
    assert!(
        !audit.contains("hello pasted") && !audit.contains(PRIOR),
        "the audit holds no text"
    );
    assert!(!reply.to_string().contains(PRIOR), "{reply}");
}

#[test]
fn rtf_paste_restores_a_rich_prior_clipboard() {
    let mut rig = rig();
    let prior_rtf = "{\\rtf1\\ansi prior {\\i styled}}";
    rig.pasteboard.set(prior_rtf.as_bytes());
    // RTF with its plain-text twin, as a rich copy holds it, is restorable.
    rig.pasteboard
        .set_types(&["public.rtf", "NSRTFPboardType", "public.utf8-plain-text"]);
    // #14056: the app shows the RTF's text, and the read-back looks for it.
    lands(&rig, "bold text");
    let reply = paste(
        &mut rig,
        "p1",
        json!({"pid": pid(), "window_id": WINDOW, "text": RTF, "format": "rtf"}),
    );
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(rig.pasteboard.written(), [RTF, prior_rtf]);
    assert_eq!(rig.pasteboard.rich_reads.load(Ordering::SeqCst), 1);
    assert_eq!(done_line(&rig)["paste_format"], "rtf");
}

#[test]
fn paste_restores_the_clipboard_when_the_key_fails() {
    let mut rig = rig();
    rig.snap("s1");
    // #14056: the pre-paste read-back revives an ended session, so the key itself meets it.
    rig.daemon(|d| d.end_session_at("press_key"));
    let reply = paste(&mut rig, "p1", text("secret-ish"));
    assert_eq!(reply["code"], "outcome_unknown", "{reply}");
    assert_eq!(rig.pasteboard.written(), ["secret-ish", PRIOR]);
    assert_eq!(rig.pasteboard.get(), PRIOR.as_bytes());
    assert_eq!(done_line(&rig)["clipboard_restored"], true);
}

#[test]
fn paste_restores_the_clipboard_when_the_write_fails() {
    let mut rig = rig();
    // Use 1 reads the prior clipboard; use 2, the text write, fails.
    rig.pasteboard.fail_use.store(2, Ordering::SeqCst);
    let reply = paste(&mut rig, "p1", text("never sent"));
    assert_eq!(reply["code"], "clipboard_error", "{reply}");
    assert!(keys_sent(&rig).is_empty(), "no key without the text");
    assert_eq!(rig.pasteboard.written(), [PRIOR]);
    assert_eq!(rig.pasteboard.get(), PRIOR.as_bytes());
}

#[test]
fn failed_restore_clears_the_clipboard() {
    let mut rig = rig();
    // Use 3, the restore, fails; the fallback clear (use 4) works.
    rig.pasteboard.fail_use.store(3, Ordering::SeqCst);
    lands(&rig, "grant secret");
    let reply = paste(&mut rig, "p1", text("grant secret"));
    assert_eq!(reply["code"], "clipboard_restore_failed", "{reply}");
    assert_eq!(reply["cleared"], true, "{reply}");
    assert_eq!(reply["paste"]["ok"], true, "the key itself ran: {reply}");
    assert_eq!(
        rig.pasteboard.get(),
        b"",
        "the pasted text is not left behind"
    );
    let line = done_line(&rig);
    assert_eq!(line["clipboard_restored"], false, "{line}");
    assert_eq!(line["clipboard_cleared"], true, "{line}");
}

#[test]
fn failed_restore_and_clear_report_it() {
    let mut rig = rig();
    // From use 3 on every write fails: the restore and the clear.
    rig.pasteboard.fail_from.store(3, Ordering::SeqCst);
    let reply = paste(&mut rig, "p1", text("grant secret"));
    assert_eq!(reply["code"], "clipboard_restore_failed", "{reply}");
    assert_eq!(reply["cleared"], false, "{reply}");
    let line = done_line(&rig);
    assert_eq!(line["clipboard_restored"], false, "{line}");
    assert_eq!(line["clipboard_cleared"], false, "{line}");
}

#[test]
fn prior_clipboard_with_other_types_is_refused_before_any_write() {
    let cases: [&[&str]; 4] = [
        // A Finder file copy: the file URL plus its name as text.
        &["public.file-url", "public.utf8-plain-text"],
        // A browser or spreadsheet copy: HTML plus plain text.
        &["public.html", "public.utf8-plain-text"],
        // Copy Image: the image plus its URL as text.
        &["public.png", "public.utf8-plain-text"],
        // A dynamic alias is not known to be text.
        &[
            "dyn.ah62d4rv4gu8yc6durvwwa3xmrvw1gkdusm1044pxqyuha2pxsvw0e55bsmwca7d3sbwu",
            "public.utf8-plain-text",
        ],
    ];
    for types in cases {
        let mut rig = rig();
        rig.pasteboard.set_types(types);
        let reply = paste(&mut rig, "p1", text("x"));
        assert_eq!(reply["code"], "paste_prior_not_text", "{types:?}: {reply}");
        assert_eq!(rig.pasteboard.uses.load(Ordering::SeqCst), 0, "{types:?}");
        assert!(keys_sent(&rig).is_empty());
    }
    // A failed type read refuses too.
    let mut rig = rig();
    *rig.pasteboard.types.lock().expect("types") = Some(Err("osascript failed".into()));
    let reply = paste(&mut rig, "p1", text("x"));
    assert_eq!(reply["code"], "clipboard_error", "{reply}");
    assert_eq!(rig.pasteboard.uses.load(Ordering::SeqCst), 0);
}

#[test]
fn paste_into_a_window_that_is_not_front_is_refused_and_restored() {
    // Another window of the same app is its key window.
    let mut rig = rig();
    rig.windows
        .set(Ok(vec![win(WINDOW + 1, pid()), win(WINDOW, pid())]));
    let reply = paste(&mut rig, "p1", text("for window 1"));
    assert_eq!(reply["code"], NOT_FRONT, "{reply}");
    assert!(keys_sent(&rig).is_empty(), "no key into another window");
    // #14056: the window check runs before the clipboard is touched.
    assert_eq!(rig.pasteboard.uses.load(Ordering::SeqCst), 0);
    assert_eq!(rig.pasteboard.get(), PRIOR.as_bytes());

    // The granted window off screen, or an unreadable list: refused as well.
    rig.windows.set(Ok(Vec::new()));
    assert_eq!(paste(&mut rig, "p2", text("x"))["code"], NOT_FRONT);
    rig.windows.set(Err("CGWindowList failed".into()));
    let reply = paste(&mut rig, "p3", text("x"));
    assert_eq!(reply["code"], "window_order_unavailable", "{reply}");
    assert!(keys_sent(&rig).is_empty());
    assert_eq!(rig.pasteboard.get(), PRIOR.as_bytes());

    // Another app's window in front does not refuse the paste: #14056 sends the AX insert.
    background(&rig);
    rig.daemon(|d| d.text_area("", None));
    assert_eq!(paste(&mut rig, "p4", text("x"))["ok"], true);
    assert!(keys_sent(&rig).is_empty());
}

/// A change to the rig before the call.
type Setup = Box<dyn Fn(&Rig)>;

#[test]
fn unreadable_prior_clipboard_refuses_before_any_write() {
    let cases: [(&str, Setup); 4] = [
        (
            "clipboard_error",
            Box::new(|r: &Rig| r.pasteboard.fail_use.store(1, Ordering::SeqCst)),
        ),
        (
            "paste_prior_too_large",
            Box::new(|r: &Rig| {
                r.pasteboard
                    .set(&vec![b'a'; trusty_computer::clipboard::MAX_BYTES + 1])
            }),
        ),
        (
            "paste_prior_not_text",
            Box::new(|r: &Rig| r.pasteboard.set(&[0xff, 0xfe, 0x00])),
        ),
        // An image or a file reads as empty text and could not be written back.
        (
            "paste_prior_not_text",
            Box::new(|r: &Rig| r.pasteboard.set(b"")),
        ),
    ];
    for (code, setup) in cases {
        let mut rig = rig();
        setup(&rig);
        let reply = paste(&mut rig, "p1", text("x"));
        assert_eq!(reply["code"], code, "{reply}");
        assert!(
            rig.pasteboard.written().is_empty(),
            "{code}: nothing written"
        );
        assert!(keys_sent(&rig).is_empty(), "{code}: no key");
    }
}

fn rtf(t: &str) -> Value {
    json!({"pid": pid(), "window_id": WINDOW, "text": t, "format": "rtf"})
}

#[test]
fn paste_args_are_checked_before_the_clipboard_is_touched() {
    let p = pid();
    let big = "a".repeat(trusty_computer::clipboard::MAX_BYTES + 1);
    let cases = [
        (
            json!({"pid": p, "window_id": WINDOW, "text": "x", "path": "/etc/hosts"}),
            "paste_arg",
        ),
        (json!({"pid": p, "text": "x"}), "window_required"),
        (
            json!({"pid": p, "window_id": "1", "text": "x"}),
            "window_required",
        ),
        (
            json!({"pid": p, "window_id": WINDOW}),
            "paste_text_required",
        ),
        (
            json!({"pid": p, "window_id": WINDOW, "text": ""}),
            "paste_text_required",
        ),
        (
            json!({"pid": p, "window_id": WINDOW, "text": 7}),
            "paste_text_required",
        ),
        (
            json!({"pid": p, "window_id": WINDOW, "text": big}),
            "clipboard_too_large",
        ),
        (
            json!({"pid": p, "window_id": WINDOW, "text": "x", "format": "html"}),
            "paste_format",
        ),
        (
            json!({"pid": p, "window_id": WINDOW, "text": "x", "format": 1}),
            "paste_format",
        ),
        (
            json!({"pid": p, "window_id": WINDOW, "text": "plain", "format": "rtf"}),
            "paste_format_mismatch",
        ),
        (
            json!({"pid": p, "window_id": WINDOW, "text": RTF}),
            "paste_format_mismatch",
        ),
        (
            json!({"pid": p, "window_id": WINDOW, "text": "%!PS-Adobe-3.0"}),
            "paste_format_mismatch",
        ),
        // RTF that embeds, links or runs content is refused, whatever the case.
        (
            rtf(r"{\rtf1 {\field{\*\fldinst HYPERLINK x}{\fldrslt y}}}"),
            "paste_rtf_active",
        ),
        (
            rtf(r"{\rtf1 {\object\objemb{\*\objdata 0102}}}"),
            "paste_rtf_active",
        ),
        (
            rtf(r"{\rtf1 {\*\fldinst INCLUDEPICTURE x}}"),
            "paste_rtf_active",
        ),
        (rtf(r"{\rtf1 \FIELD x}"), "paste_rtf_active"),
        (rtf(r"{\rtf1 {\*\template x.dot}}"), "paste_rtf_active"),
        (
            rtf(r"{\rtf1 {\shp{\*\shpinst{\sp{\sn pib}}}}}"),
            "paste_rtf_active",
        ),
        (rtf(r"{\rtf1 {\sp{\sn fillBlip}}}"), "paste_rtf_active"),
        (rtf(r"{\rtf1 {\sn x}}"), "paste_rtf_active"),
        (rtf(r"{\rtf1 {\object\objocx x}}"), "paste_rtf_active"),
        (json!({"window_id": WINDOW, "text": "x"}), "pid_required"),
        (
            json!({"pid": p + 1, "window_id": WINDOW, "text": "x"}),
            "pid_out_of_scope",
        ),
        (
            json!({"pid": p, "window_id": WINDOW + 1, "text": "x"}),
            "window_out_of_scope",
        ),
    ];
    let mut rig = rig();
    for (i, (args, code)) in cases.into_iter().enumerate() {
        let reply = paste(&mut rig, &format!("a{i}"), args);
        assert_eq!(reply["code"], code, "{reply}");
    }
    assert_eq!(rig.pasteboard.uses.load(Ordering::SeqCst), 0);
    assert!(keys_sent(&rig).is_empty());
    // Text that only names a word (an escaped backslash) and a picture still paste.
    // The document text keeps the space before the picture group.
    lands(&rig, r"see \field ");
    let fine = paste(
        &mut rig,
        "ok1",
        rtf(r"{\rtf1 see \\field {\pict\pngblip 89}}"),
    );
    assert_eq!(fine["ok"], true, "{fine}");
    // TextEdit's own RTF (no shape, field or object words) pastes.
    lands(&rig, "hello bold");
    let textedit = paste(&mut rig, "ok2", rtf(TEXTEDIT_RTF));
    assert_eq!(textedit["ok"], true, "{textedit}");

    // Without the flag the call is refused, and the tool is never granted by name.
    let mut plain = Rig::new();
    plain.pasteboard.set(PRIOR.as_bytes());
    let reply = paste(&mut plain, "n1", text("x"));
    assert_eq!(reply["code"], "tool_not_granted", "{reply}");
    assert_eq!(plain.pasteboard.uses.load(Ordering::SeqCst), 0);
    let by_name = consent(
        &plain.server.operator,
        &plain.dialog,
        &grant_req(&[PASTE_TOOL], WINDOW),
    );
    assert_eq!(by_name["code"], "bad_tool", "{by_name}");
}

#[test]
fn paste_counts_as_an_action() {
    let mut rig = Rig::with_cap(&[GRANT_FLAG], WINDOW, Some(1));
    rig.pasteboard.set(PRIOR.as_bytes());
    front(&rig);
    lands(&rig, "one");
    assert_eq!(paste(&mut rig, "p1", text("one"))["ok"], true);
    assert_eq!(
        rig.inner()
            .grant(&rig.grant.id)
            .expect("grant")
            .actions_used,
        1
    );
    let uses = rig.pasteboard.uses.load(Ordering::SeqCst);
    let over = paste(&mut rig, "p2", text("two"));
    assert_eq!(over["code"], "action_cap_reached", "{over}");
    assert_eq!(
        rig.pasteboard.uses.load(Ordering::SeqCst),
        uses,
        "untouched"
    );
    assert_eq!(keys_sent(&rig).len(), 1);
}

#[test]
fn unconfirmed_paste_is_not_ok() {
    // #14056: "Pressed v" with nothing changed, a window that changed without
    // the text (the field took other input), a short text found inside other
    // input, and a cut-off paste are all no proof.
    let cases: [(&str, &str, Option<&str>); 4] = [
        ("unchanged", "hello pasted", None),
        ("changed", "hello pasted", Some("other")),
        ("short", "o", Some("other")),
        ("truncated", "hello pasted", Some("hello")),
    ];
    for (case, pasted_text, inserted) in cases {
        let mut rig = rig();
        if let Some(inserted) = inserted {
            lands(&rig, inserted);
        }
        rig.snap("s1");
        let reply = paste(&mut rig, "p1", text(pasted_text));
        assert_ne!(reply["ok"], true, "{case}: {reply}");
        assert_eq!(reply["code"], "paste_unconfirmed", "{case}: {reply}");
        assert_eq!(reply["confirmation"]["confirmed"], false, "{case}: {reply}");
        // The key ran, and the prior clipboard still came back.
        assert_eq!(keys_sent(&rig).len(), 1, "{case}");
        assert_eq!(rig.pasteboard.written(), [pasted_text, PRIOR], "{case}");
        assert_eq!(rig.pasteboard.get(), PRIOR.as_bytes(), "{case}");
        let line = done_line(&rig);
        assert_eq!(line["ok"], false, "{case}: {line}");
        assert_eq!(line["clipboard_restored"], true, "{case}: {line}");
    }
}

#[test]
fn background_plain_paste_uses_the_ax_text_route() {
    let mut rig = rig();
    background(&rig);
    rig.daemon(|d| d.text_area("", None));
    let reply = paste(&mut rig, "p1", text("hello pasted"));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["confirmation"]["confirmed"], true, "{reply}");
    let typed = calls_to(&rig, "type_text");
    assert_eq!(typed.len(), 1, "{typed:?}");
    assert_eq!(typed[0]["text"], "hello pasted");
    assert_eq!(typed[0]["pid"], json!(pid()));
    assert_eq!(typed[0]["window_id"], json!(WINDOW));
    assert_eq!(typed[0]["delivery_mode"], "background");
    assert!(typed[0].get("element_token").is_none(), "{typed:?}");
    assert!(keys_sent(&rig).is_empty(), "no key to a background app");
    assert_eq!(
        rig.pasteboard.uses.load(Ordering::SeqCst),
        0,
        "clipboard unused"
    );
    assert_eq!(
        rig.daemon(|d| d.text_area_value()).as_deref(),
        Some("hello pasted")
    );
    assert_eq!(done_line(&rig)["paste_route"], "ax_text");

    // A target without an AX text element: the insert does not land, so the paste fails.
    let mut rig = Rig::with(&[GRANT_FLAG], WINDOW);
    rig.pasteboard.set(PRIOR.as_bytes());
    background(&rig);
    let reply = paste(&mut rig, "p1", text("hello pasted"));
    assert_eq!(reply["code"], "paste_unconfirmed", "{reply}");
    assert_eq!(rig.pasteboard.uses.load(Ordering::SeqCst), 0);
    assert_eq!(rig.pasteboard.get(), PRIOR.as_bytes());
}

#[test]
fn background_rtf_paste_is_refused_before_the_clipboard() {
    let mut rig = rig();
    background(&rig);
    lands(&rig, "bold text");
    let reply = paste(
        &mut rig,
        "p1",
        json!({"pid": pid(), "window_id": WINDOW, "text": RTF, "format": "rtf"}),
    );
    assert_eq!(reply["code"], "paste_rtf_app_not_frontmost", "{reply}");
    assert_eq!(
        rig.pasteboard.uses.load(Ordering::SeqCst),
        0,
        "clipboard untouched"
    );
    assert_eq!(rig.pasteboard.get(), PRIOR.as_bytes());
    let calls = rig.daemon(|d| d.calls());
    assert!(
        calls
            .iter()
            .all(|(name, _)| name != "press_key" && name != "type_text"),
        "{calls:?}"
    );
    assert!(
        calls
            .iter()
            .all(|(_, a)| a.get("delivery_mode") != Some(&json!("foreground"))),
        "no focus steal: {calls:?}"
    );
}

#[test]
fn paste_refuses_a_window_read_without_elements() {
    // #14056: a failed read, and a read with no structured element list, prove
    // nothing; the paste is refused before the clipboard or the app is touched.
    let cases: [(&str, Setup); 2] = [
        (
            "failed",
            Box::new(|r: &Rig| r.daemon(|d| d.break_readback())),
        ),
        (
            "text only",
            Box::new(|r: &Rig| r.daemon(|d| d.set_snapshot_mode("text_only"))),
        ),
    ];
    for (case, setup) in cases {
        let mut rig = rig();
        setup(&rig);
        let reply = paste(&mut rig, "p1", text("hello pasted"));
        assert_ne!(reply["ok"], true, "{case}: {reply}");
        assert_eq!(reply["code"], "paste_unverifiable", "{case}: {reply}");
        assert_eq!(rig.pasteboard.uses.load(Ordering::SeqCst), 0, "{case}");
        assert_eq!(rig.pasteboard.get(), PRIOR.as_bytes(), "{case}");
        assert!(keys_sent(&rig).is_empty(), "{case}");
        assert!(calls_to(&rig, "type_text").is_empty(), "{case}");
    }
}

#[test]
fn paste_refuses_an_app_that_lost_the_front() {
    // #14056: frontmost at the route read, behind another app just before the key.
    let mut rig = rig();
    lands(&rig, "hello pasted");
    rig.windows.queue(Ok(vec![win(WINDOW, pid())]));
    background(&rig);
    let reply = paste(&mut rig, "p1", text("hello pasted"));
    assert_ne!(reply["ok"], true, "{reply}");
    assert_eq!(reply["code"], "paste_app_not_frontmost", "{reply}");
    assert!(keys_sent(&rig).is_empty(), "no key to a background app");
    assert_eq!(rig.pasteboard.written(), ["hello pasted", PRIOR]);
    assert_eq!(rig.pasteboard.get(), PRIOR.as_bytes());
    assert_eq!(done_line(&rig)["clipboard_restored"], true);
}

#[test]
fn rtf_text_reads_what_textedit_writes() {
    let cases = [
        // TextEdit's own RTF: tables skipped, control words dropped.
        (TEXTEDIT_RTF, "hello bold"),
        (RTF, "bold text"),
        // A backslash before a line break is a paragraph break.
        ("{\\rtf1 one\\\ntwo\\\r\nthree}", "one\ntwo\nthree"),
        ("{\\rtf1 a\\par b\\tab c}", "a\nb\tc"),
        // `\'hh` is Windows-1252, not Latin-1.
        (
            "{\\rtf1 \\'93q\\'94 \\'80 \\'e9}",
            "\u{201c}q\u{201d} \u{20ac} \u{e9}",
        ),
        // `\u` with the default one fallback character, and with `\uc0` none.
        ("{\\rtf1 caf\\u233?s}", "caf\u{e9}s"),
        ("{\\rtf1\\uc0 caf\\u233 x}", "caf\u{e9}x"),
        ("{\\rtf1\\uc2 \\u233\\'3f\\'3fx}", "\u{e9}x"),
        // `\ucN` is scoped to its group.
        ("{\\rtf1 {\\uc0 \\u233 a}\\u233?b}", "\u{e9}a\u{e9}b"),
        // A surrogate pair is one character.
        ("{\\rtf1\\uc0 \\u-10179\\u-8704 !}", "\u{1f600}!"),
        ("{\\rtf1 \\u-10179?\\u-8704?}", "\u{1f600}"),
        // Escapes, and a `\*` destination.
        ("{\\rtf1 a\\\\b\\{c\\} {\\*\\generator x;}d}", "a\\b{c} d"),
    ];
    for (rtf, shown) in cases {
        assert_eq!(rtf_text(rtf), shown, "{rtf:?}");
    }
}
