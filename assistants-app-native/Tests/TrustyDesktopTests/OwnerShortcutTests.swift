import XCTest
#if os(iOS)
@testable import Trusty
#else
@testable import TrustyDesktop
#endif

/// A stored shortcut request, what its card says, and what of an output can be sent (#14459).
@MainActor final class OwnerShortcutTests: XCTestCase {
    private func stored(_ more: String = "", shortcut: String = #"{"name":"Tea timer","text":"green"}"#, fields: String = "[]") -> OwnerRequest? {
        let json = #"{"id":"run","question":"Start it?","fields":\#(fields),"shortcut":\#(shortcut),"status":"open"\#(more)}"#
        return try? JSONDecoder().decode(OwnerRequest.self, from: Data(json.utf8))
    }

    func testAStoredShortcutIsReadByTheServersRules() throws {
        let request = try XCTUnwrap(stored(#","claimed":true"#))
        XCTAssertEqual(request.shortcut, OwnerShortcut(name: "Tea timer", text: "green"))
        XCTAssertEqual(request.claimed, true)
        XCTAssertEqual(try JSONDecoder().decode(OwnerRequest.self, from: JSONEncoder().encode(request)), request, "from the saved conversation")
        XCTAssertNil(stored(shortcut: #"{"name":" ","text":""}"#))
        XCTAssertNil(stored(shortcut: #"{"name":"a\nb","text":""}"#))
        XCTAssertNil(stored(shortcut: #"{"name":"Tea timer"}"#))
        XCTAssertNil(stored(shortcut: #"{"name":"T","text":"\#(String(repeating: "x", count: 4001))"}"#))
        XCTAssertNil(stored(fields: #"[{"name":"n","label":"L","kind":"text","required":true}]"#), "fields and a shortcut")
    }

    /// A Mac from before shortcuts stores nothing: the card says so, and the JSON never shows.
    func testABlockThatTheMacDidNotStoreSaysWhatToDo() {
        let block = "```ta-request\n" + #"{"id": "run", "question": "Start it?", "shortcut": {"name": "Tea timer", "text": "green"}}"# + "\n```"
        XCTAssertEqual(ReplyPart.parts(of: block), [.unrunnable("Start it?")])
        XCTAssertTrue(ReplyPart.unrunnableText.contains("update Trusty Assistants on the Mac"))
        XCTAssertEqual(ReplyPart.parts(of: block.replacingOccurrences(of: #""text": "green""#, with: #""url": "x""#)), [.unreadable])
    }

    func testHiddenCharactersAreShown() {
        let cases = [("green\u{202E}der", "green⟨U+202E⟩der"), ("a\u{200B}b", "a⟨U+200B⟩b"), ("a\u{00A0}b", "a⟨U+00A0⟩b"), ("a\u{3164}b", "a⟨U+3164⟩b"),
                     ("a\u{200D}b", "a⟨U+200D⟩b"), ("a\rb", "a⟨U+000D⟩b"), ("a\u{2028}b", "a⟨U+2028⟩b"), ("a\u{E0041}", "a⟨U+E0041⟩")]
        for (text, shown) in cases { XCTAssertEqual(OwnerShortcut.shown(text), shown) }
        for plain in ["one\ntwo\tthree", "über Ärger", "👩‍💻 ❤️ 1️⃣", "שלום"] { XCTAssertEqual(OwnerShortcut.shown(plain), plain) }
    }

    func testTheRowsHoldTheWholeTextAndItsLength() {
        let long = String(repeating: "word ", count: 800)
        let rows = ShortcutRows.offer(OwnerShortcut(name: "Tea\u{200B}", text: long))
        XCTAssertEqual(rows.map(\.label), ["Shortcut", "Text handed over (4000 characters)"])
        XCTAssertEqual(rows.map(\.text), ["Tea⟨U+200B⟩", long])
        XCTAssertEqual(ShortcutRows.offer(OwnerShortcut(name: "T", text: ""))[1].text, "(none)")
        XCTAssertEqual(ShortcutRows.result(["result": .text("odd"), "output": .text("")]).map(\.text),
                       ["Unknown: the device got no answer", "(none)"], "never done")
    }

    /// The limit counts Unicode scalars: an accent of its own is one more for the server and none for Swift.
    func testTheLimitCountsScalarsAndTheEscapedBytes() {
        XCTAssertTrue(OwnerShortcut.fits(String(repeating: "n", count: 4000)))
        XCTAssertFalse(OwnerShortcut.fits(String(repeating: "n", count: 4001)))
        XCTAssertFalse(OwnerShortcut.fits(String(repeating: "e\u{301}", count: 2100)), "2,100 letters, 4,200 scalars, few bytes")
        XCTAssertFalse(OwnerShortcut.fits(String(repeating: "<", count: 3000)), "each is six bytes for the server")
        XCTAssertEqual(OwnerShortcut.lineBytes("a\"\n<ü\u{202E}\u{E0041}"), 2 + 1 + 2 + 2 + 6 + 2 + 6 + 12)
    }

    func testTheFirstPartFitsAndSaysThatItIsOne() {
        for unit in ["n", "👨‍👩‍👧‍👦", "<", "世", "\u{1}"] {
            let whole = String(repeating: unit, count: 5000)
            let part = OwnerShortcut.firstPart(of: whole)
            XCTAssertTrue(OwnerShortcut.fits(part), unit)
            XCTAssertTrue(part.hasSuffix("\n[Only the first part. The whole output has \(OwnerShortcut.count(whole)) characters.]"), unit)
            XCTAssertTrue(part.hasPrefix(String(repeating: unit, count: 200)), unit)
        }
    }
}
