//! Formatted paste with clipboard restore (issue #13165): the argument checks,
//! the grant flag, the `cmd+v` key sent to the granted window, the prior
//! clipboard restored on success and on every failure, and the action count.
//!
//! Every case runs over the real sockets on the fake daemon and a fake
//! pasteboard (`common::rig`); nothing touches the user's clipboard.

mod common;

use std::sync::atomic::Ordering;

use common::rig::{Rig, WINDOW, consent, grant_req, pid};
use serde_json::{Value, json};
use trusty_computer::paste::{GRANT_FLAG, PASTE_TOOL};

const PRIOR: &str = "the user's own copy";
const RTF: &str = "{\\rtf1\\ansi {\\b bold} text}";

fn rig() -> Rig {
    let rig = Rig::with(&[GRANT_FLAG], WINDOW);
    rig.pasteboard.set(PRIOR.as_bytes());
    rig
}

fn paste(rig: &mut Rig, rid: &str, args: Value) -> Value {
    rig.call(PASTE_TOOL, rid, args)
}

fn text(t: &str) -> Value {
    json!({"pid": pid(), "window_id": WINDOW, "text": t})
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
    rig.daemon(|d| d.set_effect("confirmed"));
    let reply = paste(&mut rig, "p1", text("hello pasted"));
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["confirmation"]["confirmed"], true, "{reply}");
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
    let session = rig.inner().supervisor.session().to_owned();
    rig.daemon(|d| d.end_session(&session));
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
    let fine = paste(
        &mut rig,
        "ok1",
        rtf(r"{\rtf1 see \\field {\pict\pngblip 89}}"),
    );
    assert_eq!(fine["ok"], true, "{fine}");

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
