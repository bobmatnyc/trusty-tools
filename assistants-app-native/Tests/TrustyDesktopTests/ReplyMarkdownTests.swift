import Foundation
import XCTest
#if os(iOS)
@testable import Trusty
#else
@testable import TrustyDesktop
#endif

/// One invented reply with every pattern of #14390, for the tests and the pictures.
enum ReplyMarkdownSample {
    static let text = """
    ## Garden plan for the week

    The **north bed** is dry, and the *mint* needs shade. See [the plan](https://example.com/plan) and run `water --bed 3`.

    The second paragraph stands apart from the first one,
    and this line break stays.

    ---

    ### What to do first

    - Water the tomatoes early in the morning, before the sun reaches the wall, so that the soil stays wet for longer.
    - Move the pots:
      - the small ones to the bench, where the wind does not reach them and the afternoon light is weaker
      - the large ones stay
    - Cut the hedge.

      This second paragraph belongs to the hedge and lines up with its text.

    9. Call the nursery about the pear tree and ask whether they can deliver it on a day without frost.
    10. Buy two bags of soil.

    #### Costs

    1. Compare the prices.
    2) Keep the receipts.

    | Item | Price | Note |
    |------|------:|------|
    | Soil | **12** | two bags, delivered |
    | Rope | 3 | `a|b` |

    | Plant | Bed | Light in the morning | Light in the evening | Water each week | Remarks for the helper |
    |---|---|---|---|---|---|
    | Tomatoes | south wall | full sun from eight | half shade | three cans | tie them up when they lean |

    > Plant after the last frost.
    > Not before.

    ```sh
    # not a heading
    ---
    - not a list **or bold**
    ```

    C# and #123 are plain, and so is
    -5 degrees at night.
    """
}

/// The rules, also for the web page (#14390):
/// 1. A line break stays. Neighbouring paragraphs are divided by a blank line. A fence starts with 3 or more of ` or ~.
/// 2. Heading: 1 to 6 `#`, then a space and text; closing `#` after a space go. Rule: 3 or more of one of - * _, also right below text.
/// 3. List markers: `-`, `*`, `•`, or digits with `.` or `)`, then a space and text. `+` is no marker, and a line that starts with `+` ends an item.
/// 4. Every marker shows as written, in its own column: `-`, `*`, `•`, "01.", "4)". Never a bullet for a `-`.
/// 5. Numbers are never counted: "1. 1. 1." shows 1, 1, 1.
/// 6. In a paragraph, only a bullet or the number 1 starts a list. Two spaces more than the marker's indent belong to its item.
/// 7. A quote starts with `> `, then, after any * _ ` ~, a letter or quotation mark; any other run of `>` lines stays text. A running quote
///    takes each line with a space, `>` or the line end after its `>`.
/// 8. Code stays as written up to its closing fence or the end; the text after the opening marks always shows as a small label.
/// 9. Table: a row with `|`, then a `|---|` line with as many cells. `\|` and `|` in inline code are text. A wide table scrolls sideways.
/// 10. From a line that starts with "Pending action " on, everything is verbatim. While arriving, a last line of marks only waits.
final class ReplyMarkdownTests: XCTestCase {
    private func blocks(_ text: String) -> [ReplyBlock] {
        var document = ReplyDocument()
        return document.update(text, streaming: false)
    }

    private func plain(_ text: String, line: UInt = #line) {
        XCTAssertEqual(blocks(text), [.paragraphs([text])], line: line)
    }

    private func item(_ marker: String, _ text: String) -> ReplyItem { ReplyItem(marker: marker, blocks: [.paragraphs([text])]) }

    func testTheSampleHasEveryBlockInOrder() {
        let kinds = blocks(ReplyMarkdownSample.text).map { block -> String in
            switch block {
            case .heading(let level, _): "h\(level)"
            case .paragraphs(let all): "p\(all.count)"
            case .code: "code"
            case .rule: "rule"
            case .list(let items): "list\(items.count)"
            case .quote: "quote"
            case .table(let rows): "table\(rows.count)"
            case .verbatim: "verbatim"
            }
        }
        XCTAssertEqual(kinds, ["h2", "p2", "rule", "h3", "list5", "h4", "list2", "table3", "table2", "quote", "code", "p1"])
    }

    func testHeadingsLoseTheirMarksAndKeepTheirLevel() {
        for level in 1...6 {
            XCTAssertEqual(blocks(String(repeating: "#", count: level) + " Title"), [.heading(level: level, text: "Title")])
        }
        XCTAssertEqual(blocks("## Title ##"), [.heading(level: 2, text: "Title")])
        XCTAssertEqual(blocks("# About C#"), [.heading(level: 1, text: "About C#")])
        XCTAssertEqual(blocks("Above\n## Title\nBelow"), [.paragraphs(["Above"]), .heading(level: 2, text: "Title"), .paragraphs(["Below"])])
    }

    func testOrdinaryTextIsNotTakenForMarks() {
        for text in ["#tag", "C# is a language", "#123 is open", "####### seven", "-5 degrees", "-- a remark", "— a dash", "--",
                     "1.5 litres", "2+2", ">5 people", ">= 5 items", ">$100", "> 5 people", "> €5\n> or more", "a\n> 5\n> b", "+ 5", "> -5 degrees\n> at night", "> **5** a day", "> - 5", "> [x]", ">\n> x", ">word", "in\n1986. We moved", "a | b", "*so* it is", "x\ny"] { plain(text) }
    }

    func testRulesStandAlsoRightBelowText() {
        for rule in ["---", "***", "___", "- - -", "----------"] { XCTAssertEqual(blocks(rule), [.rule], rule) }
        XCTAssertEqual(blocks("Text\n---\nMore"), [.paragraphs(["Text"]), .rule, .paragraphs(["More"])])
    }

    func testListsKeepNestingParagraphsAndNumbers() {
        XCTAssertEqual(blocks("- one\n  - inner\n- two\n\n  more\nend"), [.list([
            ReplyItem(marker: "-", blocks: [.paragraphs(["one"]), .list([item("-", "inner")])]),
            ReplyItem(marker: "-", blocks: [.paragraphs(["two", "more\nend"])]),
        ])])
        XCTAssertEqual(blocks("1. a\n  - b\n\n2) c"), [.list([
            ReplyItem(marker: "1.", blocks: [.paragraphs(["a"]), .list([item("-", "b")])]), item("2)", "c"),
        ])])
        XCTAssertEqual(blocks("1. a\n1. b\n1. c"), [.list([item("1.", "a"), item("1.", "b"), item("1.", "c")])])
        XCTAssertEqual(blocks("3. a\n7. b"), [.list([item("3.", "a"), item("7.", "b")])])
        XCTAssertEqual(blocks("- a\n\nafter"), [.list([item("-", "a")]), .paragraphs(["after"])])
    }

    func testSignsBeforeFiguresStay() {
        XCTAssertEqual(blocks("Balance: 100\n- 20\n+ 5"), [.paragraphs(["Balance: 100"]), .list([item("-", "20")]), .paragraphs(["+ 5"])])
        XCTAssertEqual(blocks("* $5\n- **20** less\n- EUR 250\n• a"),
                       [.list([item("*", "$5"), item("-", "**20** less"), item("-", "EUR 250"), item("•", "a")])])
    }

    func testNumbersStayAsWritten() {
        func markers(_ numbers: [String]) -> [String] {
            guard case .list(let items)? = blocks(numbers.map { $0 + " x" }.joined(separator: "\n")).first else { return [] }
            return items.map(\.marker)
        }
        for written in [["1.", "2.", "2.", "4."], ["01.", "02."], ["01.", "1."], ["2)", "2)"],
                        ["1.", "1.", "1."], ["1.", "1.", "2."]] { XCTAssertEqual(markers(written), written) }
    }

    func testARunningQuoteMayHoldFigures() {
        for first in ["one", "*one*", "\"one\"", "“one”", "Één"] {
            XCTAssertEqual(blocks("> " + first), [.quote([.paragraphs([first])])], first)
        }
        XCTAssertEqual(blocks("> Costs:\n> 5 a day\n>\n> $6"), [.quote([.paragraphs(["Costs:\n5 a day", "$6"])])])
        XCTAssertEqual(blocks("> one\n>= 5"), [.quote([.paragraphs(["one"])]), .paragraphs([">= 5"])])
    }

    func testTheWordsAfterAFenceShow() {
        XCTAssertEqual(blocks("```sh save this file\nx\n```"), [.code("x", note: "sh save this file")])
        XCTAssertEqual(blocks("``` sh \nx\n```"), [.code("x", note: "sh")])
    }

    func testCodeIsNotChanged() {
        let code = "# x\n---\n- y **z**\n\n  | a |"
        XCTAssertEqual(blocks("```sh\n\(code)\n```\nafter"), [.code(code, note: "sh"), .paragraphs(["after"])])
        XCTAssertEqual(blocks("~~~\n```\n~~~"), [.code("```")])
        XCTAssertEqual(blocks("- a\n  ```\n  x\n    y\n  ```"), [.list([ReplyItem(marker: "-", blocks: [.paragraphs(["a"]), .code("x\n  y")])])])
        XCTAssertEqual(blocks("```\nopen"), [.code("open")])
        plain("Use `---` and ```# x``` here")
        XCTAssertEqual(String(ReplyInline.formatted("Use `**a**` here").characters), "Use **a** here")
    }

    func testTablesAndQuotes() {
        XCTAssertEqual(blocks("a | b\n--|:-:\n1 | `x|y`\nafter"), [.table([["a", "b"], ["1", "`x|y`"]]), .paragraphs(["after"])])
        XCTAssertEqual(blocks("| a\\|b | |\n|---|---|"), [.table([["a|b", ""]])])
        XCTAssertEqual(blocks("> one\n> - two\n>> deep"), [.quote([.paragraphs(["one"]), .list([item("-", "two")]), .quote([.paragraphs(["deep"])])])])
    }

    func testAPendingActionStaysAsReceived() {
        let action = "Pending action 7\n# keep **this**\n- as it is"
        XCTAssertEqual(blocks("Look:\n" + action), [.paragraphs(["Look:"]), .verbatim(action)])
    }

    func testInlineEmphasisLinksAndCodeWork() {
        let text = ReplyInline.formatted("**a** *b* `c` [d](https://example.com)")
        XCTAssertEqual(String(text.characters), "a b c d")
        for intent in [InlinePresentationIntent.stronglyEmphasized, .emphasized, .code] {
            XCTAssertTrue(text.runs.contains { $0.inlinePresentationIntent?.contains(intent) == true })
        }
        XCTAssertTrue(text.runs.contains { $0.link != nil })
    }

    func testAReplyInPiecesEndsAsTheSavedOne() {
        let nasty = "\n1. a\n\n\n   b\n> q\n``` \n**x\n\n``\n---\n\n| a |\n|-\n- \r\n- é\u{301}\r\nPending action 1\n# x"
        let almostATable = "p\na|b\n-|-x\n\nq\nc|d\n-|-\n1|2\n\nr"
        for text in [ReplyMarkdownSample.text, ReplyMarkdownSample.text + nasty, nasty, almostATable] {
            for size in [1, 3, 17] {
                var document = ReplyDocument()
                var arrived = "", piece = ""
                for (i, scalar) in text.unicodeScalars.enumerated() {
                    piece.unicodeScalars.append(scalar)
                    guard i % size == 0 else { continue }
                    arrived.unicodeScalars.append(contentsOf: piece.unicodeScalars)
                    piece = ""
                    _ = document.update(arrived, streaming: true)
                    // The settled part never hides a difference from a fresh read.
                    var kept = document
                    XCTAssertEqual(kept.update(arrived, streaming: false), blocks(arrived), "after \(i) of size \(size)")
                }
                XCTAssertEqual(document.update(text, streaming: false), blocks(text))
            }
        }
    }

    func testAnotherTextStartsAgain() {
        var document = ReplyDocument()
        _ = document.update("# A\n\nb\n\n# C\n", streaming: true)
        XCTAssertEqual(document.update("x", streaming: false), [.paragraphs(["x"])])
    }

    func testMarksWaitAndOpenEmphasisIsClosedWhileStreaming() {
        func arriving(_ text: String) -> [ReplyBlock] {
            var document = ReplyDocument()
            return document.update(text, streaming: true)
        }
        for marks in ["#", "##", "-", "--", "``", "1.", "|--", "* "] {
            XCTAssertEqual(arriving("Text\n\n" + marks), [.paragraphs(["Text"])], marks)
        }
        for (text, shown) in [("a **bo", "a **bo**"), ("a **bo ", "a **bo**"), ("a **bo*", "a **bo**"), ("a **", "a "),
                              ("a `co", "a `co`"), ("`x ** y` z", "`x ** y` z"), ("2 ** 3", "2 ** 3"), ("**a** b", "**a** b")] {
            XCTAssertEqual(arriving(text), [.paragraphs([shown])], text)
        }
        XCTAssertEqual(arriving("- a **b"), [.list([item("-", "a **b**")])])
        XCTAssertEqual(arriving("```\na **b"), [.code("a **b")])
    }

    /// 400 lines in 400 updates: reading all of it each time would be about 80,000 lines.
    func testAnUpdateReadsOnlyTheEnd() {
        var document = ReplyDocument(), text = ""
        for i in 0..<100 {
            for line in ["## Part \(i)\n", "Words of part \(i).\n", "- a point\n", "\n"] {
                text += line
                _ = document.update(text, streaming: true)
            }
        }
        XCTAssertLessThan(document.linesRead, 4_000)
        XCTAssertEqual(document.update(text, streaming: false), blocks(text))
    }

    func testDeepNestingEnds() {
        XCTAssertEqual(blocks(String(repeating: "> ", count: 5_000) + "x").count, 1)
        XCTAssertEqual(blocks((0..<200).map { String(repeating: "  ", count: $0) + "- x" }.joined(separator: "\n")).count, 1)
    }
}
