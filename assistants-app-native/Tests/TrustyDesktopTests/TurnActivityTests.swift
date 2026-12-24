import CryptoKit
import os
import XCTest
@testable import TrustyDesktop

final class TurnActivityTests: XCTestCase {
    private func send(_ a: inout TurnActivity, _ kind: String, _ state: String?, _ name: String? = nil,
                      text: String? = "private", at now: ContinuousClock.Instant = .now) {
        a.receive(kind, .init(text: text, error: nil, name: name, state: state), at: now)
    }

    func testStream() {
        var a = TurnActivity()
        send(&a, "connected", nil)
        send(&a, "progress", "dispatched")
        send(&a, "keepalive", nil)
        XCTAssertEqual(a.status, "With the assistant")
        XCTAssertTrue(a.steps.isEmpty)
        XCTAssertTrue(a.live.isEmpty, "no step and no clock before a real step event")
        send(&a, "inference", "running")
        XCTAssertEqual(a.status, "Thinking")
        send(&a, "inference", "done")
        send(&a, "tool", "running", "gmail_search")
        XCTAssertEqual(a.status, "Searching mail")
        send(&a, "tool", "done", "gmail_search")
        send(&a, "tool", "failed", "/private/path")
        send(&a, "handoff", nil)
        send(&a, "chunk", nil)
        XCTAssertEqual(a.status, "Writing the reply")
        XCTAssertEqual(a.steps.compactMap(\.activityDetail),
                       ["Thinking", "Searching mail", "Using a tool failed", "Delegating work"])
        XCTAssertNil(TurnStep(kind: "text", text: "private").activityDetail)
        XCTAssertEqual(TurnStep(kind: "inference", ms: 62500).activityDetail, "Thinking · 1m 2s")
    }

    /// #14098: steps keep their arrival order, their own start and their end, also when two run at once.
    func testStepsKeepOrderStartAndEnd() {
        var a = TurnActivity()
        let t0 = ContinuousClock.now
        send(&a, "inference", "running", at: t0 + .seconds(2))
        send(&a, "inference", "done", at: t0 + .seconds(3))
        send(&a, "tool", "running", "mcp__gworkspace__gmail_search", at: t0 + .seconds(4))
        send(&a, "tool", "running", "web_search", at: t0 + .seconds(5))
        send(&a, "tool", "done", "mcp__gworkspace__gmail_search", at: t0 + .seconds(6))
        XCTAssertEqual(a.live.map(\.row.key), ["thinking", "mail-search", "web"])
        XCTAssertEqual(a.live.map(\.state), [.done, .done, .running])
        XCTAssertEqual(a.live.map(\.start), [2, 4, 5].map { t0 + .seconds($0) })
        send(&a, "tool", "failed", "web_search")
        XCTAssertEqual(a.live.last?.state, .failed)
        XCTAssertEqual(a.live.last?.accessibilityLabel, "Searching the web failed")
    }

    /// #14098: the summary lists every step once, in start order, with its own end and never a raw name.
    func testTheSummaryShowsEachStepsOwnEnd() {
        var a = TurnActivity()
        send(&a, "tool", "running", "gmail_read")
        send(&a, "tool", "running", "web_search")
        send(&a, "tool", "running", "host.example.com")
        send(&a, "tool", "failed", "web_search")
        send(&a, "tool", "done", "gmail_read")
        XCTAssertEqual(a.steps.compactMap(\.activityDetail), ["Reading mail", "Searching the web failed"])
        a.end()
        XCTAssertEqual(a.steps.compactMap(\.activityDetail), ["Reading mail", "Searching the web failed", "Using a tool ended"])
        XCTAssertEqual(a.live.last?.accessibilityLabel, "Using a tool, ended")
        XCTAssertEqual(["done", "failed", "running"].map { TurnStep(kind: "tool", name: "gmail_read", state: $0).activityDetail },
                       ["Reading mail", "Reading mail failed", "Reading mail ended"], "a saved turn's own state")
    }

    /// #14098: the reply text, a failure or the end of the stream leaves no step running.
    func testReplyFailureAndDoneSettleTheLiveStep() {
        for (end, state) in [("failure", LiveStep.State.ended), ("done", .ended), ("chunk", .done)] {
            var a = TurnActivity()
            send(&a, "tool", "running", "web_search")
            XCTAssertEqual(a.live.map(\.state), [.running])
            send(&a, end, nil)
            XCTAssertEqual(a.live.map(\.state), [state], end)
        }
    }
}

/// #14098: the one table of words and icons.
final class StepTableTests: XCTestCase {
    private struct Case: Decodable { let kind: String; let name: String?; let key: String; let label: String }

    func testTheSharedCasesGiveTheSharedWordsAndNoPrivateText() throws {
        let file = URL(filePath: #filePath).deletingLastPathComponent()
            .appending(path: "../../../crates/trusty-assistants/tests/fixtures/step_cases.json").standardizedFileURL
        let cases = try JSONDecoder().decode([Case].self, from: Data(contentsOf: file))
        XCTAssertGreaterThan(cases.count, 10)
        for c in cases {
            let row = try XCTUnwrap(StepTable.row(kind: c.kind, name: c.name))
            XCTAssertEqual(row.key, c.key, c.name ?? c.kind)
            XCTAssertEqual(row.label, c.label, c.name ?? c.kind)
        }
        XCTAssertNil(StepTable.row(kind: "text", name: nil))
    }

    func testEveryRowHasARealSymbolAndNoToolIsListedTwice() {
        XCTAssertGreaterThan(StepTable.rows.count, 20)
        for row in StepTable.rows {
            XCTAssertNotNil(NSImage(systemSymbolName: row.symbol, accessibilityDescription: nil), row.symbol)
        }
        XCTAssertEqual(Set(StepTable.rows.map(\.key)).count, StepTable.rows.count)
        let tools = StepTable.rows.flatMap(\.tools)
        XCTAssertEqual(Set(tools).count, tools.count)
        for key in ["send", "upload", "wait", "stop", "reply", "thinking", "delegate", "tool"] {
            XCTAssertEqual(StepTable.row(key).key, key)
        }
    }
}

/// #14098: what the one line holds in each state of a turn.
final class StepLineTests: XCTestCase {
    private func activity(_ names: [String]) -> TurnActivity {
        var a = TurnActivity()
        for (i, name) in names.enumerated() {
            a.receive("tool", .init(text: nil, error: nil, name: name, state: "running"))
            if i < names.count - 1 { a.receive("tool", .init(text: nil, error: nil, name: name, state: "done")) }
        }
        return a
    }

    func testBeforeAnyStepTheLineShowsTheKnownState() {
        let waiting = StepLine(TurnActivity(), status: "With the assistant", stopping: false)
        XCTAssertEqual([waiting.icon.key, waiting.label], ["wait", "With the assistant"])
        XCTAssertTrue(waiting.earlier.isEmpty)
        XCTAssertNil(waiting.step)
    }

    func testTheNewestStepIsNamedAndTheEarlierOnesStayInOrder() {
        let line = StepLine(activity(["gmail_read", "search_docs", "web_search"]), status: "x", stopping: false)
        XCTAssertEqual(line.earlier.map(\.row.key), ["mail-read", "doc-search"])
        XCTAssertEqual(line.label, "Searching the web")
        XCTAssertEqual(line.step?.state, .running)
    }

    /// Large text drops the visible "+N"; the newest part then says it.
    func testADroppedCountIsStillSpoken() {
        let line = StepLine(activity(["gmail_read", "search_docs", "web_search"]), status: "x", stopping: false)
        XCTAssertEqual(line.spoken(), "Searching the web, running")
        XCTAssertEqual(line.spoken(uncounted: 2), "Searching the web, running, 2 earlier steps")
        XCTAssertEqual(line.spoken(uncounted: 1), "Searching the web, running, 1 earlier step")
    }

    func testFailureStopAndReplyChangeTheLine() {
        var a = activity(["gmail_read"])
        let stopping = StepLine(a, status: "x", stopping: true)
        XCTAssertEqual([stopping.icon.key, stopping.label], ["stop", "Stopping"])
        XCTAssertNil(stopping.step, "no clock while stopping")
        a.receive("tool", .init(text: nil, error: nil, name: "gmail_read", state: "failed"))
        XCTAssertEqual(StepLine(a, status: "x", stopping: false).label, "Reading mail failed")
        a.receive("chunk", .init(text: "private words", error: nil, name: nil, state: nil))
        let reply = StepLine(a, status: "x", stopping: false)
        XCTAssertEqual([reply.icon.key, reply.label], ["reply", "Writing the reply"])
        XCTAssertEqual(reply.earlier.map(\.row.key), ["mail-read"])
    }
}

/// Serves one turn whose stream the test writes event by event.
private final class SteppedTransport: URLProtocol, @unchecked Sendable {
    static let stream = OSAllocatedUnfairLock<SteppedTransport?>(uncheckedState: nil)
    /// The turn request, held until the test calls `accept`.
    static let turn = OSAllocatedUnfairLock<SteppedTransport?>(uncheckedState: nil)

    static func accept() {
        guard let open = turn.withLock({ $0 }) else { return }
        open.client?.urlProtocol(open, didLoad: Data(#"{"turn_id":"turn_s","thread":{"id":"s","assistant":"demo","name":"Demo","project":"Inbox"}}"#.utf8))
        open.client?.urlProtocolDidFinishLoading(open)
    }

    static func write(_ event: String, _ data: String, end: Bool = false) {
        guard let open = stream.withLock({ $0 }) else { return }
        open.client?.urlProtocol(open, didLoad: Data("event: \(event)\ndata: \(data)\n\n".utf8))
        if end { open.client?.urlProtocolDidFinishLoading(open) }
    }
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let path = request.url!.path
        let streaming = path.hasSuffix("/stream/turn_s"), turn = path.hasSuffix("/chat/turn")
        let response = HTTPURLResponse(url: request.url!, statusCode: streaming || turn ? 200 : 404, httpVersion: "HTTP/1.1",
                                       headerFields: ["Content-Type": streaming ? "text/event-stream" : "application/json"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        if streaming { Self.stream.withLock { $0 = self }; return }
        if turn { Self.turn.withLock { $0 = self }; return }
        client?.urlProtocol(self, didLoad: Data("{}".utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

/// #14098: the row's data through a whole turn of the store.
@MainActor final class LiveTurnTests: XCTestCase {
    private func until(_ what: String, _ done: () -> Bool) async throws {
        for _ in 0..<500 {
            if done() { return }
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTFail("timed out: " + what)
    }

    func testTheRowFollowsTheTurnAndIsGoneAfterItEndsOrFails() async throws {
        for end in ["done", "failure", "lost"] {
            SteppedTransport.stream.withLock { $0 = nil }
            SteppedTransport.turn.withLock { $0 = nil }
            let configuration = URLSessionConfiguration.ephemeral
            configuration.protocolClasses = [SteppedTransport.self]
            let session = NativeSession(port: 1, signer: .init(), challenge: "steps", process: Process(),
                                        input: Pipe().fileHandleForWriting, configuration: configuration)
            defer { session.close() }
            let store = ChatStore(api: .init(session: session))
            let key = ThreadKey(assistant: "demo", thread: "s")
            store.messages[key] = [Message(id: "old", fromUser: false, text: "An older reply")]
            store.drafts[key] = "A synthetic question"
            let turn = Task { await store.send(key) }
            try await until("the send") { SteppedTransport.turn.withLock { $0 != nil } }
            XCTAssertNotNil(store.started[key])
            XCTAssertEqual(store.messages[key]?.map(\.id), ["old"])
            XCTAssertFalse(LiveActivityRow.atEnd(store.messages[key] ?? [], store: store, key: key), "no row under an older message")
            SteppedTransport.accept()
            try await until("stream open") { SteppedTransport.stream.withLock { $0 != nil } }
            XCTAssertNotNil(store.started[key])
            XCTAssertEqual(store.messages[key]?.map(\.id), ["old", "turn_s.user"], "the prompt once")
            XCTAssertTrue(LiveActivityRow.atEnd(store.messages[key] ?? [], store: store, key: key), "under the prompt")

            SteppedTransport.write("tool", #"{"state":"running","name":"gmail_read"}"#)
            try await until("tool step") { store.turnActivity[key]?.live.map(\.row.key) == ["mail-read"] }
            if end == "done" {
                SteppedTransport.write("tool", #"{"state":"done","name":"gmail_read","ms":20}"#)
                SteppedTransport.write("chunk", #"{"text":"Synthetic answer."}"#)
                try await until("reply text") { store.messages[key]?.last?.fromUser == false }
                XCTAssertFalse(LiveActivityRow.atEnd(store.messages[key] ?? [], store: store, key: key), "above the reply text")
                XCTAssertNotNil(store.started[key], "the row stays while the turn runs")
                SteppedTransport.write("done", "{}", end: true)
            } else if end == "lost" {
                SteppedTransport.write("chunk", #"{"text":"Part of an answer."}"#)
                try await until("reply text") { store.messages[key]?.last?.fromUser == false }
                SteppedTransport.write("tool", #"{"state":"running","name":"web_search"}"#, end: true)
            } else {
                SteppedTransport.write("failure", #"{"error":"synthetic failure"}"#, end: true)
            }
            await turn.value
            XCTAssertNil(store.started[key], end)
            XCTAssertNil(store.turnActivity[key], end)
            if end == "lost" {
                XCTAssertNotNil(store.errors[key])
                XCTAssertEqual(store.messages[key]?.last?.steps.compactMap(\.activityDetail), ["Reading mail", "Searching the web ended"])
                continue
            }
            XCTAssertEqual(store.errors[key], end == "done" ? nil : "synthetic failure")
            if end == "done" { XCTAssertEqual(store.messages[key]?.last?.steps.compactMap(\.activityDetail), ["Reading mail · <1s"]) }
        }
    }
}
