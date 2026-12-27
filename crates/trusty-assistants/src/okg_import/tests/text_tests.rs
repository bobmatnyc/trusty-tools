//! Tests of the text and address rules. Every name is invented. #14391

use crate::okg_import::text::{body, line, recipients, untag};

fn plain(text: &str) -> String {
    body(Some(text), None)
}

#[test]
fn the_text_of_others_is_left_out() {
    for quoted in [
        "On Mon, 2 Mar 2026 at 10:00, Bo Marsh <bo@example.org> wrote:\n> Hi",
        "On Mon, 2 Mar 2026 at 10:00,\nBo Marsh <bo@example.org>\nwrote:\nHi",
        "---------- Forwarded message ---------\nFrom: Bo",
        "-----Original Message-----\nHi",
        "________________________________\nHi",
        "Begin forwarded message:\n\nHi",
        "From: Bo Marsh <bo@example.org>\nHi",
        "From: Marsh, Bo\nSent: Monday, March 2, 2026\nTo: Ada",
    ] {
        let text = plain(&format!("Mine.\r\n\r\n{quoted}"));
        assert_eq!(text, "Mine.", "{quoted}");
    }
    assert_eq!(plain("One.\n> Theirs.\nTwo.\u{0}"), "One.\nTwo.");
    // Words that only look like a header stay.
    let own = "From: here it is far.\nOn Monday we meet.";
    assert_eq!(plain(own), own);

    let html = "<html><head><style>p{}</style></head><body><p>Mine &amp;\n yours.</p>\
                <div>Second<br>third</div><div class=\"gmail_quote\">On Monday Bo wrote:\
                <blockquote>Hi</blockquote></div></body></html>";
    let want = "Mine & yours.\n\nSecond\nthird";
    assert_eq!(body(None, Some(html)), want);
    assert_eq!(body(Some(" \n"), Some(html)), want);
    assert_eq!(body(Some("Plain."), Some(html)), "Plain.");
    let apple = "<div>Mine</div><blockquote type=\"cite\">Hi</blockquote>";
    assert_eq!(body(None, Some(apple)), "Mine");
    assert_eq!(body(None, None), "");
}

/// The cases of the second conversion's own test, and the forms the review
/// of this import named.
#[test]
fn quotes_in_every_known_form_are_cut() {
    for quoted in [
        "*From:* A <a@example.org>\n*Sent:* x",
        "From: Someone\nSent: Monday\nTo: Me\nSubject: x",
        "From: Someone\nTo: Me\n\nCc: You\nSubject: x",
        "Le lun. 1 janv. 2026 à 10:00, A <a@example.org> a écrit :",
        "Von: Someone\nGesendet: Montag\nAn: Me",
        "Am 1. Januar 2026 schrieb A <a@example.org>:",
        "El 1 ene 2026, A escribió:",
        "2026-01-01 10:00 GMT+01:00, A <a@example.org>:",
        "On Mon, Jan 1, 2026 at 1:00 PM A Very Long Name\n<a.long.address@example.org>\nwrote:",
        "On Mon, Jan 1, 2026\nat 1:00 PM A Very Long Name\n<a@example.org>\nwrote:",
        "-----Original Message-----",
        "Original message",
        "From: A Date: Monday Subject: x",
    ] {
        let text = plain(&format!("OWN\n\n{quoted}\nBAD"));
        assert_eq!(text, "OWN", "{quoted}");
    }
    for html in [
        "<div>OWN</div><div class='gmail_quote'>BAD</div>",
        "<div>OWN</div><div class=\"x gmail_quote\">BAD</div>",
        "<div>OWN</div><div dir=ltr class=gmail_attr>BAD</div>",
        "<p>OWN</p><p><b>From:</b>\nA B<br><b>Sent:</b> x<br>BAD</p>",
        "OWN<div>On Mon, Jan 1, 2026 A wrote:</div><div>BAD</div>",
        "<!-- a > BAD --><p>OWN</p>",
        "<p>OWN</p><div id=\"divRplyFwdMsg\">BAD</div>",
        "<p>OWN</p><hr id='reply-intro'>BAD",
        "<p>OWN</p><blockquote type=cite>BAD</blockquote>",
        "<p>OWN</p><blockquote>BAD</blockquote>",
    ] {
        assert_eq!(body(None, Some(html)), "OWN", "{html}");
    }
    for own in [
        "Dear A,\nI wrote: nothing\nEND",
        "Meet at 10:30, then lunch:\n- soup\nEND",
        "The class is gmail_quote, see <div>.\nEND",
    ] {
        assert_eq!(plain(own), own);
    }
}

#[test]
fn odd_characters_are_left_out() {
    let odd = "a\u{81}\u{ffff}\u{7f}\u{fdd0}\u{1fffe}b\r\nc\rd\u{2028}e\u{85}f\tg";
    assert_eq!(plain(odd), "ab\nc\nd\ne\nf\tg");
    assert_eq!(line("Odd \u{81}\u{7f} end\u{2029} x"), "Odd end x");
    let to = recipients(&["\"Bo\u{7f} Marsh\" <bo@example.org>".to_string()]);
    assert_eq!(to[0].0, "Bo Marsh");
}

#[test]
fn a_tag_is_no_part_of_an_own_address() {
    for (address, want) in [
        ("ada+x@example.com", "ada@example.com"),
        ("ada+x+y@example.com", "ada@example.com"),
        ("ada@example.com", "ada@example.com"),
        ("ada@ex+ample.com", "ada@ex+ample.com"),
    ] {
        assert_eq!(untag(address), want);
    }
}

#[test]
fn a_calendar_reply_keeps_only_its_answer() {
    assert_eq!(
        plain("Ada Lind has accepted this\ninvitation.\n\nBoat day\nBring Cy's map."),
        "Ada Lind has accepted this invitation."
    );
    assert_eq!(
        plain("Ada has tentatively accepted this invitation\nAgenda"),
        "Ada has tentatively accepted this invitation"
    );
}

#[test]
fn each_address_is_one_recipient() {
    let headers = [
        "Bo@Example.org, \"Marsh, Bo\" <bo@example.org>; <cy+x@example.org>".to_string(),
        "'Dee O. Day' <dee=a@example.org>, =?utf-8?q?E?= <eve@example.org>".to_string(),
        "Crew: fay@example.org, gil@example.org;, no address, \"Open <hal@example.org>".to_string(),
    ];
    let got = recipients(&headers);
    let want = [
        ("Marsh, Bo", "bo@example.org"),
        ("", "cy+x@example.org"),
        ("Dee O. Day", "dee=a@example.org"),
        ("", "eve@example.org"),
        ("", "fay@example.org"),
        ("", "gil@example.org"),
        ("Open", "hal@example.org"),
    ];
    let want = want.map(|(n, a)| (n.to_string(), a.to_string()));
    assert_eq!(got, want);
    assert!(recipients(&["undisclosed-recipients:;".to_string()]).is_empty());
}
