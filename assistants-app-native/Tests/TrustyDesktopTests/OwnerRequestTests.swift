import SwiftUI
import XCTest
#if os(iOS)
@testable import Trusty
#else
@testable import TrustyDesktop
#endif

/// The block of a reply: what is a question, what is one plain line, and what stays readable (#14331).
@MainActor final class OwnerRequestTests: XCTestCase {
    private let json = #"{"id": "pick-slot", "question": "Which slot?", "fields": [{"name": "slot", "label": "Slot", "kind": "choice", "choices": ["am", "pm"], "required": true}, {"name": "remote", "label": "Remote", "kind": "bool", "required": true}, {"name": "note", "label": "Note", "kind": "text", "required": false}]}"#
    private var fence: String { "```ta-request\n" + json + "\n```" }

    private func stored() throws -> OwnerRequest { try XCTUnwrap(OwnerRequest.parse(fence)) }

    /// A one-field request with `old` replaced by `new`, in its fence.
    private func variant(_ old: String, _ new: String) -> String {
        let base = #"{"id": "a", "question": "Q", "fields": [{"name": "n", "label": "L", "kind": "text", "required": true}]}"#
        XCTAssertTrue(base.contains(old), old)
        return "```ta-request\n" + base.replacingOccurrences(of: old, with: new) + "\n```"
    }

    private func words(_ parts: [ReplyPart]) -> String {
        parts.map { part in
            switch part {
            case .prose(let text): text
            case .question(let request): request.question
            case .unanswerable(let text): text
            case .arriving: ReplyPart.arrivingText
            case .unreadable: ReplyPart.unreadableText
            }
        }.joined(separator: "|")
    }

    func testAStoredRequestTakesThePlaceOfItsBlock() throws {
        let request = try stored()
        XCTAssertEqual(ReplyPart.parts(of: "Before.\n\n" + fence + "\n", request: request), [.prose("Before.\n\n"), .question(request)])
        XCTAssertEqual(ReplyPart.parts(of: "No block", request: request), [.prose("No block"), .question(request)])
        XCTAssertEqual(ReplyPart.parts(of: fence), [.unanswerable("Which slot?")], "without a stored request there is no form")
        XCTAssertEqual(ReplyPart.parts(of: "```swift\nlet a = 1\n```"), [.prose("```swift\nlet a = 1\n```")])
    }

    /// Every cut of an arriving reply: no JSON, and the text for speech only grows.
    func testNoCutOfAnArrivingReplyShowsJSON() {
        let reply = "Two times are free. Pick one.\n\n" + fence
        let finished = ReplyPart.spoken(reply, final: true)
        for count in 0...reply.count {
            let cut = String(reply.prefix(count))
            for text in [words(ReplyPart.parts(of: cut, streaming: true)), words(ReplyPart.parts(of: cut)),
                         ReplyPart.spoken(cut, final: false), ReplyPart.spoken(cut, final: true)] {
                XCTAssertFalse(text.contains("{") || text.contains("pick-slot") || text.contains("ta-r"), "\(count): " + text)
            }
            XCTAssertTrue(finished.hasPrefix(ReplyPart.spoken(cut, final: false)), "\(count)")
        }
        XCTAssertEqual(finished, "Two times are free. Pick one.\n\n\nWhich slot?")
    }

    func testTheServersRulesAndLimits() {
        func good(_ text: String) -> Bool { OwnerRequest.parse(text) != nil }
        XCTAssertTrue(good(variant(#""Q""#, "\"" + String(repeating: "q", count: 1000) + "\"")))
        XCTAssertTrue(good(variant(#""L""#, "\"" + String(repeating: "l", count: 200) + "\"")))
        XCTAssertTrue(good("Text\n" + variant(#""Q""#, #""Q""#) + " \n\n"))
        let field = #"{"name": "n", "label": "L", "kind": "text", "required": true}"#
        func fields(_ count: Int) -> String {
            variant(field, (0..<count).map { field.replacingOccurrences(of: #""n""#, with: "\"n\($0)\"") }.joined(separator: ","))
        }
        func choices(_ list: String) -> String { variant(#""text""#, #""choice", "choices": "# + list) }
        XCTAssertTrue(good(fields(12)))
        XCTAssertTrue(good(choices(#"["a", "b"]"#)))
        let bad: [(String, String)] = [
            ("question", variant(#""Q""#, "\"" + String(repeating: "q", count: 1001) + "\"")),
            ("blank question", variant(#""Q""#, #""  ""#)),
            ("label", variant(#""L""#, "\"" + String(repeating: "l", count: 201) + "\"")),
            ("label with a newline", variant(#""L""#, #""a\nb""#)),
            ("id", variant(#""a""#, #""a b""#)),
            ("id too long", variant(#""a""#, "\"" + String(repeating: "a", count: 65) + "\"")),
            ("extra key", variant(#""id""#, #""approve": true, "id""#)),
            ("status in the block", variant(#""id""#, #""status": "answered", "id""#)),
            ("unknown kind", variant(#""text""#, #""approval""#)),
            ("number as a flag", variant("true", "1")),
            ("13 fields", fields(13)),
            ("no field", fields(0)),
            ("same name twice", variant(field, field + "," + field)),
            ("no choices", choices("[]")),
            ("same choice twice", choices(#"["a", "a"]"#)),
            ("21 choices", choices("[" + (0..<21).map { "\"\($0)\"" }.joined(separator: ",") + "]")),
            ("choices on a text field", variant(#""text""#, #""text", "choices": ["a"]"#)),
            ("over 8 KiB", variant(#""Q""#, #""Q""# + String(repeating: " ", count: 8 * 1024))),
            ("text after it", fence + "\nMore"),
            ("two blocks", fence + "\n" + fence),
            ("not closed", "```ta-request\n" + json),
            ("not JSON", "```ta-request\nnot json\n```")
        ]
        for (name, text) in bad {
            XCTAssertFalse(good(text), name)
            let shown = words(ReplyPart.parts(of: text))
            XCTAssertTrue(shown.contains(ReplyPart.unreadableText), name)
            XCTAssertFalse(shown.contains("{") || shown.contains("not json"), name)
        }
    }

    func testTheRestOfTheReplyStaysReadable() {
        let line = ReplyPart.unreadable
        let cases: [(String, String, [ReplyPart])] = [
            ("closed", "A\n```ta-request\n{]\n```\nB", [.prose("A\n"), line, .prose("B")]),
            ("cut off", "A\n```ta-request\n{\"id\": \"x\", \"que", [.prose("A\n"), line]),
            ("cut off in the opening line", "A\n```ta-re", [.prose("A\n"), line]),
            ("cut off, then text", "```ta-request\n{\"id\":\n\n\"question\"\n\nB\nC", [line, .prose("B\nC")]),
            ("no closing fence, then text", "```ta-request\n" + json + "\nB\n\n```\nC\n```", [line, .prose("B\n\n```\nC\n```")]),
            ("no closing fence, then code", "```ta-request\n{\n```swift\nC\n```", [line, .prose("```swift\nC\n```")]),
            ("one line", "```ta-request " + json + "\n```\nB", [line, .prose("B")]),
            ("indented", "  ```ta-request\n  {}\n  ```\nB", [line, .prose("B")]),
            ("in a quote", "> ```ta-request\n> {}\n> ```\nB", [line, .prose("B")]),
            ("another version", "```TA-Request-v2\n{}\n```\nB", [line, .prose("B")]),
            ("Windows line ends", "A\r\n```ta-request\r\n{]\r\n```\r\nB", [.prose("A\r\n"), line, .prose("B")]),
            ("named in a sentence", "Use a ta-request block.", [.prose("Use a ta-request block.")])
        ]
        for (name, text, parts) in cases { XCTAssertEqual(ReplyPart.parts(of: text), parts, name) }
    }

    /// The gate's own text stays as received, as on the web page, and a question in it gets no form in its place.
    func testAPendingActionStaysAsReceived() throws {
        let pending = "Pending action 7\nbody:\n" + fence
        XCTAssertEqual(ReplyPart.parts(of: "Look:\n" + pending), [.prose("Look:\n"), .prose(pending)])
        let request = try stored()
        XCTAssertEqual(ReplyPart.parts(of: pending, request: request), [.question(request), .prose(pending)])
    }

    func testTheAnswerIsTheOwnerTurnTheServerWrites() throws {
        let request = try stored()
        let values = request.complete(["slot": .text("pm"), "note": .text("bring the \"draft\"\nplease / é")])
        XCTAssertEqual(request.answerText(values), """
        Answer to request pick-slot:
        slot: "pm"
        remote: false
        note: "bring the \\"draft\\"\\nplease / é"
        """)
        XCTAssertEqual(request.answerText(request.complete(["note": .text("")])), "Answer to request pick-slot:\nslot: null\nremote: false\nnote: null")
        XCTAssertEqual(request.gap(in: request.complete([:]))?.name, "slot", "a checkbox left alone is an answer")
        XCTAssertNil(request.gap(in: values))
    }

    /// A stored request that is not valid is no request; it never costs the rest of the conversation.
    func testSavedTurnsCarryTheirRequest() throws {
        func turns(_ request: String) throws -> [SavedTurn] {
            try JSONDecoder().decode([SavedTurn].self, from: Data(#"[{"turn_id":"r1","text":"Q","reply":"A","state":"done","request":\#(request)}]"#.utf8))
        }
        let open = String(json.dropLast())
        let answered = open + #", "status": "answered", "values": {"slot": "pm", "remote": true}, "answer_turn": "turn_a", "answered_at": 1.5}"#
        let request = try XCTUnwrap(try turns(answered)[0].messages.last?.request)
        XCTAssertEqual(request.status, .answered)
        XCTAssertEqual(request.values, ["slot": .text("pm"), "remote": .flag(true)])
        for bad in ["null", "7", "{}", json, open + #", "status": "approved"}"#] {
            let messages = try turns(bad)[0].messages
            XCTAssertEqual(messages.last?.text, "A", bad)
            XCTAssertNil(messages.last?.request, bad)
        }
        // The cached conversation keeps it, and one written before this change still reads.
        let saved = try JSONEncoder().encode(Message(id: "r1", fromUser: false, text: "A", request: request))
        XCTAssertEqual(try JSONDecoder().decode(Message.self, from: saved).request, request)
    }

    // MARK: What is drawn

    private func image(_ message: Message, width: CGFloat = 360) throws -> Data {
        let view = ReplyBody(message: message, streaming: false) { Text(verbatim: $0) }.frame(width: width)
        let renderer = ImageRenderer(content: view)
        renderer.scale = 1
        #if os(iOS)
        return try XCTUnwrap(renderer.uiImage?.pngData())
        #else
        return try XCTUnwrap(renderer.nsImage?.tiffRepresentation)
        #endif
    }

    func testEachStateLooksDifferentAndAnAnsweredQuestionShowsItsValues() throws {
        let request = try stored()
        func picture(_ request: OwnerRequest) throws -> Data {
            try image(Message(id: "r1", fromUser: false, text: fence, replyTurnID: "r1", request: request))
        }
        let states = [request, request.settled(.dismissed), request.settled(.answered, values: ["slot": .text("am")]),
                      request.settled(.answered, values: ["slot": .text("pm")])]
        let pictures = try states.map { try picture($0) }
        XCTAssertEqual(Set(pictures).count, 4)
    }

    /// Where the app cannot answer: the options as text, one line that says where to answer, and no form.
    func testAQuestionWithoutAFormShowsItsOptionsAsText() throws {
        let request = try stored()
        XCTAssertEqual(request.fields.map(OwnerRequest.readable),
                       ["Slot (required)\n• am\n• pm", "Remote (required)\n• Yes\n• No", "Note"])
        XCTAssertEqual(ReplyPart.elsewhereText, "Answer on the Mac or the web page.")
        #if os(iOS)
        XCTAssertFalse(OwnerRequest.answeredHere, "the phone answers only once its gateway lets it (#14331)")
        #else
        XCTAssertTrue(OwnerRequest.answeredHere)
        #endif
        func picture(_ block: OwnerRequestBlock) throws -> Data {
            let renderer = ImageRenderer(content: block.frame(width: 360))
            #if os(iOS)
            return try XCTUnwrap(renderer.uiImage?.pngData())
            #else
            return try XCTUnwrap(renderer.nsImage?.tiffRepresentation)
            #endif
        }
        func text(_ request: OwnerRequest) throws -> Data {
            try picture(OwnerRequestBlock(request: request, store: nil, key: nil, turn: "r1", answerable: false))
        }
        let form = try picture(OwnerRequestBlock(request: request, store: nil, key: nil, turn: "r1", answerable: true))
        let open = try text(request)
        XCTAssertNotEqual(open, form)
        let answered = try text(request.settled(.answered, values: ["slot": .text("pm")]))
        let dismissed = try text(request.settled(.dismissed))
        XCTAssertEqual(Set([open, answered, dismissed]).count, 3, "each state shows")
    }

    /// A link written in the question is drawn in full, as its own characters.
    func testTheQuestionIsPlainText() throws {
        func height(_ question: String) -> CGFloat {
            let request = OwnerRequest(id: "a", question: question, fields: [.init(name: "n", label: "L", kind: .text, required: false)], status: .dismissed)
            let renderer = ImageRenderer(content: OwnerRequestBlock(request: request, store: nil, key: nil, turn: "r1").frame(width: 160))
            #if os(iOS)
            return renderer.uiImage?.size.height ?? 0
            #else
            return renderer.nsImage?.size.height ?? 0
            #endif
        }
        XCTAssertGreaterThan(height("[Open](https://example.com/a/rather/long/address)"), height("Open"))
    }
}
