import CryptoKit
import Foundation
import XCTest
import os
#if os(iOS)
@testable import Trusty
#else
@testable import TrustyDesktop
#endif

/// The chat service's answer, dismiss, cancel, stream and history routes, for one open question on turn `r1`.
private final class RequestServer: URLProtocol, @unchecked Sendable {
    enum Mode { case normal, busy, blocked, lostReceipt, deadStream, cutStream, unread, offline }
    struct State {
        var mode = Mode.normal
        var status = "open"
        var calls: [(path: String, body: Data)] = []
    }
    static let state = OSAllocatedUnfairLock(initialState: State())
    static func posts(_ end: String) -> [Data] { state.withLock { $0.calls.filter { $0.path.hasSuffix(end) }.map { $0.body } } }

    static func request(_ status: String) -> String {
        let values = status == "answered" ? #","values":{"slot":"pm","sure":false},"answer_turn":"turn_a""# : ""
        return #"{"id":"pick","question":"Which slot?","fields":[{"name":"slot","label":"Slot","kind":"choice","choices":["am","pm"],"required":true},{"name":"sure","label":"Sure","kind":"bool","required":false}],"status":"\#(status)"\#(values)}"#
    }
    static let thread = #"{"id":"t","assistant":"sample","name":"Test","project":"Inbox"}"#

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        let path = request.url!.path
        var body = Data()
        if let input = request.httpBodyStream {
            input.open()
            defer { input.close() }
            var buffer = [UInt8](repeating: 0, count: 4096)
            while case let n = input.read(&buffer, maxLength: buffer.count), n > 0 { body.append(contentsOf: buffer.prefix(n)) }
        }
        let answer: (Int, String, String)? = Self.state.withLock { [body] state in
            state.calls.append((path, body))
            if state.mode == .offline { return nil }
            if path.hasSuffix("/turns/r1/request/answer") {
                if state.mode == .busy { return (409, "application/json", #"{"error":"assistant is busy; answer when its turn ends"}"#) }
                if state.mode == .blocked { return (404, "text/html", "<html></html>") }
                if state.status != "open" { return (409, "application/json", #"{"error":"request is \#(state.status), not open"}"#) }
                state.status = "answered"
                if state.mode == .lostReceipt { return nil }
                return (200, "application/json", #"{"turn_id":"turn_a","attachments":[],"thread":\#(Self.thread),"request":\#(Self.request("answered"))}"#)
            }
            if path.hasSuffix("/turns/r1/request/dismiss") {
                if state.mode == .blocked { return (404, "text/html", "<html></html>") }
                if state.status != "open" { return (409, "application/json", #"{"error":"request is \#(state.status), not open"}"#) }
                state.status = "dismissed"
                return (200, "application/json", #"{"request":\#(Self.request("dismissed")),"thread":\#(Self.thread)}"#)
            }
            if path.hasSuffix("/chat/cancel/turn_a") {
                state.status = "open"
                return (200, "application/json", #"{"turn_id":"turn_a","state":"interrupted"}"#)
            }
            if path.hasSuffix("/chat/stream/turn_a") {
                if state.mode == .deadStream { return (502, "text/html", "") }
                if state.mode == .cutStream {
                    state.status = "open" // Stop, or a failed turn: the server opens the question again.
                    return (200, "text/event-stream", "event: chunk\ndata: {\"text\":\"Boo\"}\n\n")
                }
                return (200, "text/event-stream", "event: chunk\ndata: {\"text\":\"Booked.\"}\n\nevent: done\ndata: {}\n\n")
            }
            if path.hasSuffix("/threads/t") {
                let turn = #"{"turn_id":"r1","text":"Book","reply":"Pick one.","state":"done","request":\#(Self.request(state.status))}"#
                let unread = #",{"turn_id":"turn_a","text":"Answer","reply":"","state":"open"}"#
                let next = state.mode == .unread ? unread : state.status == "answered" ? #",{"turn_id":"turn_a","text":"Answer","reply":"Booked.","state":"done"}"# : ""
                return (200, "application/json", #"{"turns":[\#(turn)\#(next)]}"#)
            }
            return (404, "application/json", "{}")
        }
        guard let (code, type, text) = answer else {
            client?.urlProtocol(self, didFailWithError: URLError(.networkConnectionLost))
            return
        }
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: "HTTP/1.1",
                                                              headerFields: ["Content-Type": type])!, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
}

/// An answer goes the web page's way, once, and leaves the message box alone, on the Mac and the phone (#14331).
@MainActor final class OwnerRequestStoreTests: XCTestCase {
    private let key = ThreadKey(assistant: "sample", thread: "t")
    private let answers: [String: OwnerRequest.Value] = ["slot": .text("pm")]
    private var session: NativeSession!
    private var store: ChatStore!

    override func setUp() async throws {
        RequestServer.state.withLock { $0 = .init() }
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [RequestServer.self]
        #if os(iOS)
        session = NativeSession(key: .simulator(.init()), base: URL(string: "https://fixture.invalid/api")!,
                                challenge: "request", configuration: config)
        #else
        session = NativeSession(port: 1, signer: .init(), challenge: "request", process: Process(),
                                input: Pipe().fileHandleForWriting, configuration: config)
        #endif
        store = ChatStore(api: .init(session: session, streamPauses: []))
        store.selection = key
        await store.load(key)
        XCTAssertEqual(status, .open)
    }

    override func tearDown() async throws {
        #if os(iOS)
        session.transport.invalidateAndCancel()
        #else
        session.close()
        #endif
    }

    private var status: OwnerRequest.Status? { store.request("r1", in: key)?.status }
    private func mode(_ mode: RequestServer.Mode) { RequestServer.state.withLock { $0.mode = mode } }

    func testTheAnswerGoesTheWebPagesWayAndLeavesTheDraftAlone() async throws {
        store.drafts[key] = "Typed"
        store.addAttachments([DraftAttachment(name: "notes.txt", data: Data([1]))], to: key)
        store.draftBox.imports(key).notice = "Only the first picture of the animation is sent."
        let note = await store.answerRequest("r1", in: key, with: answers)
        XCTAssertNil(note)
        let posts = RequestServer.posts("/request/answer")
        XCTAssertEqual(posts.count, 1)
        let sent = try XCTUnwrap(JSONSerialization.jsonObject(with: posts[0]) as? [String: Any])
        XCTAssertEqual(sent["id"] as? String, "pick")
        XCTAssertEqual(sent["values"] as? NSDictionary, ["slot": "pm", "sure": false])
        XCTAssertTrue(RequestServer.posts("/chat/turn").isEmpty, "an answer is not a typed message")
        XCTAssertEqual(store.messages[key]?.map(\.text), ["Book", "Pick one.", "Answer to request pick:\nslot: \"pm\"\nsure: false", "Booked."])
        XCTAssertEqual(status, .answered)
        XCTAssertEqual(store.drafts[key], "Typed")
        XCTAssertEqual(store.attachments[key]?.count, 1)
        XCTAssertNotNil(store.draftBox.imports(key).notice)
        XCTAssertNil(store.errors[key])
    }

    func testADoubleTapAndAReloadSendOneAnswer() async {
        let chat = store!, thread = key, values = answers // `async let` must not carry the test case along.
        async let first = chat.answerRequest("r1", in: thread, with: values)
        async let second = chat.answerRequest("r1", in: thread, with: values)
        _ = await (first, second)
        XCTAssertEqual(RequestServer.posts("/request/answer").count, 1)
        await store.load(key)
        XCTAssertEqual(status, .answered)
        XCTAssertEqual(store.request("r1", in: key)?.values?["slot"], .text("pm"))
        _ = await store.answerRequest("r1", in: key, with: answers)
        _ = await store.dismissRequest("r1", in: key)
        XCTAssertEqual(RequestServer.posts("/request/answer").count, 1)
        XCTAssertTrue(RequestServer.posts("/request/dismiss").isEmpty)
    }

    /// The Mac, the phone or the web page was first, after this conversation was loaded.
    func testTheOtherDeviceWasFirst() async {
        for (saved, shown) in [("answered", OwnerRequest.Status.answered), ("dismissed", .dismissed)] {
            for dismissing in [false, true] {
                RequestServer.state.withLock { $0.status = "open" }
                await store.load(key)
                RequestServer.state.withLock { $0.status = saved }
                let note = dismissing ? await store.dismissRequest("r1", in: key) : await store.answerRequest("r1", in: key, with: answers)
                XCTAssertEqual(note, ChatStore.decidedElsewhere)
                XCTAssertEqual(status, shown)
                XCTAssertNil(store.errors[key])
            }
        }
        XCTAssertTrue(RequestServer.posts("/stream/turn_a").isEmpty)
    }

    func testARefusedAnswerKeepsTheQuestionAndSaysWhy() async {
        for (mode, reason) in [(RequestServer.Mode.busy, "Not sent: assistant is busy; answer when its turn ends"),
                               (.blocked, "Not sent: TA refused the request.")] {
            self.mode(mode)
            let note = await store.answerRequest("r1", in: key, with: answers)
            XCTAssertEqual(note, reason)
            XCTAssertEqual(status, .open)
            XCTAssertNil(store.errors[key], "the reason stands in the question")
            XCTAssertEqual(store.messages[key]?.count, 2)
        }
        mode(.offline)
        let note = await store.answerRequest("r1", in: key, with: answers)
        XCTAssertEqual(note?.hasPrefix("Not confirmed: "), true)
        let sent = RequestServer.posts("/request/answer").count
        store.busy = [key]
        let busy = await store.answerRequest("r1", in: key, with: answers)
        XCTAssertEqual(busy?.hasPrefix("Not sent: the assistant is busy."), true)
        store.busy = []
        let gap = await store.answerRequest("r1", in: key, with: [:])
        XCTAssertEqual(gap, "Slot is required")
        XCTAssertEqual(RequestServer.posts("/request/answer").count, sent, "neither was sent")
    }

    func testALostReceiptIsNotCalledUnsent() async {
        mode(.lostReceipt)
        let note = await store.answerRequest("r1", in: key, with: answers)
        XCTAssertNil(note)
        XCTAssertEqual(status, .answered)
    }

    /// The assistant reads an answer only when its turn streams.
    func testAnAnswerWhoseStreamNeverOpensIsTakenBack() async {
        mode(.deadStream)
        let note = await store.answerRequest("r1", in: key, with: answers)
        XCTAssertEqual(RequestServer.posts("/chat/cancel/turn_a").count, 1)
        XCTAssertEqual(note, ChatStore.answerLost)
        XCTAssertEqual(status, .open)
        mode(.normal)
        let again = await store.answerRequest("r1", in: key, with: answers)
        XCTAssertNil(again)
        XCTAssertEqual(status, .answered)
    }

    func testAStoppedReplyIsNotCalledUndelivered() async {
        mode(.cutStream)
        let note = await store.answerRequest("r1", in: key, with: answers)
        XCTAssertEqual(note, ChatStore.answerCut)
        XCTAssertEqual(status, .open)
        XCTAssertTrue(RequestServer.posts("/chat/cancel/turn_a").isEmpty, "an opened stream is left alone")
    }

    /// A lock came after the server took the answer and before its turn streamed.
    func testAnAnswerWithoutAReplySaysSo() async throws {
        RequestServer.state.withLock { $0.status = "answered"; $0.mode = .unread }
        await store.load(key)
        XCTAssertTrue(store.awaitsReply(try XCTUnwrap(store.request("r1", in: key)), in: key))
        mode(.normal)
        await store.load(key)
        XCTAssertFalse(store.awaitsReply(try XCTUnwrap(store.request("r1", in: key)), in: key))
    }

    func testDismissSendsNoTurnAndAFailureCanBeRepeated() async {
        store.drafts[key] = "Typed"
        mode(.blocked)
        let refused = await store.dismissRequest("r1", in: key)
        XCTAssertEqual(refused, "Not dismissed: TA refused the request.")
        XCTAssertEqual(status, .open)
        mode(.offline)
        let unknown = await store.dismissRequest("r1", in: key)
        XCTAssertEqual(unknown?.hasPrefix("Not confirmed: "), true, "neither the receipt nor the saved state came")
        XCTAssertEqual(status, .open)
        mode(.normal)
        let chat = store!, thread = key // `async let` must not carry the test case along.
        async let first = chat.dismissRequest("r1", in: thread)
        async let second = chat.dismissRequest("r1", in: thread)
        let notes = await [first, second]
        XCTAssertEqual(notes, [nil, nil])
        XCTAssertEqual(RequestServer.posts("/request/dismiss").count, 3, "one refused, one offline, one for the double tap")
        XCTAssertEqual(store.drafts[key], "Typed")
        XCTAssertEqual(status, .dismissed)
        XCTAssertEqual(store.messages[key]?.count, 2)
        _ = await store.answerRequest("r1", in: key, with: answers)
        XCTAssertTrue(RequestServer.posts("/request/answer").isEmpty)
    }
}
