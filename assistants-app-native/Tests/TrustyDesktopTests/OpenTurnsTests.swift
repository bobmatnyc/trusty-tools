import Foundation
import XCTest
import os
@testable import TrustyDesktop

/// A Mac that accepts one turn as ta-chat's server.py does: the post only stores it, the first stream request that
/// arrives claims and runs it, and every later one gets 410. A turn that nothing claimed stays open for good, and a
/// cancel of it makes it interrupted. A claimed turn answers each history read with the next of `states`.
private final class TurnMac: URLProtocol, @unchecked Sendable {
    /// What happens to one stream request before it is a plain success.
    enum Fault: Sendable { case status(Int), unreachable, answerLost }
    struct State: Sendable {
        var stream = ""
        /// The last one repeats.
        var states: [String] = []
        /// One per stream request, in order; none left means that the request arrives.
        var faults: [Fault] = []
        var cancelCode = 200
        /// True from the start: a turn that ran before this store.
        var claimed = true
        var cancelled = false
        var posts = 0, streams = 0, reads = 0, cancels = 0
    }
    static let state = OSAllocatedUnfairLock(initialState: State())
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    /// Nil: no answer arrives.
    private static func answer(_ path: String) -> (Int, String, String)? {
        let json = "application/json"
        return state.withLock { state -> (Int, String, String)? in
            if path.hasSuffix("/chat/turn") {
                state.posts += 1
                state.claimed = false
                return (200, json, #"{"turn_id":"v","thread":{"id":"t","assistant":"sample","name":"Test","project":"Inbox"}}"#)
            }
            if path.hasSuffix("/stream/v") {
                state.streams += 1
                switch state.faults.isEmpty ? nil : state.faults.removeFirst() {
                case .status(let code): return (code, "text/html", "")
                case .unreachable: return nil
                case .answerLost: state.claimed = true; return nil
                case nil: break
                }
                if state.claimed { return (410, json, #"{"error":"turn already streamed"}"#) }
                state.claimed = true
                return (200, "text/event-stream", state.stream)
            }
            if path.hasSuffix("/chat/cancel/v") {
                state.cancels += 1
                guard state.cancelCode == 200 else { return (state.cancelCode, "text/html", "") }
                if !state.claimed { state.claimed = true; state.cancelled = true }
                return (200, json, #"{"turn_id":"v","state":"\#(state.cancelled ? "interrupted" : state.states.last ?? "open")"}"#)
            }
            var turn = "open"
            if state.cancelled { turn = "interrupted" } else if state.claimed { turn = state.states[min(state.reads, state.states.count - 1)] }
            state.reads += 1
            let reply = turn == "done" ? "All done." : ""
            return (200, json, #"{"turns":[{"turn_id":"v","text":"Hello","reply":"\#(reply)","state":"\#(turn)"}]}"#)
        }
    }

    override func startLoading() {
        guard let (code, type, text) = Self.answer(request.url!.path) else {
            client?.urlProtocol(self, didFailWithError: URLError(.networkConnectionLost))
            return
        }
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: "HTTP/1.1",
                                                              headerFields: ["Content-Type": type])!, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

@MainActor final class OpenTurnsTests: XCTestCase {
    private let key = ThreadKey(assistant: "sample", thread: "t")
    private static let short = [Duration](repeating: .milliseconds(5), count: 3)

    private func open(stream: String = "", states: [String] = ["done"], faults: [TurnMac.Fault] = []) -> ChatStore {
        TurnMac.state.withLock { $0 = .init(stream: stream, states: states, faults: faults) }
        return newStore()
    }

    /// Another store on the same Mac, as after an unlock.
    private func newStore(pauses: [Duration] = OpenTurnsTests.short, clock: SignInClock = .live, box: DraftBox? = nil) -> ChatStore {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [TurnMac.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "open", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: config, authority: SignInAuthority(clock: clock))
        let store = ChatStore(api: ChatAPI(session: session, streamPauses: pauses), draftBox: box)
        store.selection = key
        return store
    }

    private func send(_ store: ChatStore) async {
        store.messages[key] = []
        store.drafts[key] = "Hello"
        await store.send(key)
    }

    private func assertNotStarted(_ store: ChatStore, _ name: String, line: UInt = #line) {
        XCTAssertEqual(store.errors[key], UnopenedStream.message, name, line: line)
        XCTAssertEqual(store.messages[key]?.map(\.text), ["Hello"], name + ": the words stay, and nothing waits", line: line)
        XCTAssertNil(store.openTurns[key], name, line: line)
    }

    func testLostStreamIsReadAgainAndAFailedTurnIsNot() async throws {
        let cut = "event: chunk\ndata: {\"text\":\"Work\"}\n\n"
        let store = open(stream: cut, states: ["open", "open", "done"])
        await send(store)
        XCTAssertEqual(store.reading.count, 1, "the view reads again")
        await store.follow(key, pause: .milliseconds(5))
        XCTAssertEqual(store.messages[key]?.last?.text, "All done.")
        XCTAssertNil(store.errors[key])
        let mac = TurnMac.state.withLock { $0 }
        XCTAssertEqual([mac.posts, mac.streams, mac.reads, mac.cancels], [1, 1, 3, 0], "the message and its stream go once")

        let failed = open(stream: "event: failure\ndata: {\"error\":\"No model\"}\n\n", states: ["failed"])
        await send(failed)
        XCTAssertEqual(failed.errors[key], "No model")
        XCTAssertEqual(failed.reading.count, 0)
    }

    func testStreamThatOpensAtTheSecondTryRunsOnce() async {
        for fault in [TurnMac.Fault.status(502), .status(503), .unreachable] {
            let store = open(stream: "event: chunk\ndata: {\"text\":\"All done.\"}\n\nevent: done\ndata: {}\n\n", faults: [fault])
            await send(store)
            XCTAssertNil(store.errors[key], "\(fault)")
            XCTAssertEqual(store.messages[key]?.last?.text, "All done.", "\(fault)")
            XCTAssertEqual(store.reading.count, 0, "\(fault)")
            let mac = TurnMac.state.withLock { $0 }
            XCTAssertEqual([mac.posts, mac.streams, mac.cancels], [1, 2, 0], "\(fault)")
        }
    }

    func testStreamThatNeverOpensKeepsItsErrorAndIsCancelled() async {
        for (fault, tries) in [(TurnMac.Fault.status(502), 4), (.unreachable, 4), (.status(404), 1)] {
            let store = open(faults: Array(repeating: fault, count: 4))
            await send(store)
            assertNotStarted(store, "\(fault)")
            XCTAssertEqual(store.reading.count, 0, "\(fault)")
            for _ in 0..<2 { await store.load(key) }
            assertNotStarted(store, "\(fault), read again")
            let mac = TurnMac.state.withLock { $0 }
            XCTAssertEqual([mac.posts, mac.streams, mac.cancels], [1, tries, 1], "\(fault)")
        }

        // The cancel fails too; the first read that finds the Mac well again repeats it.
        let store = open(faults: Array(repeating: .status(503), count: 4))
        TurnMac.state.withLock { $0.cancelCode = 503 }
        await send(store)
        await store.load(key)
        assertNotStarted(store, "cancel failed")
        TurnMac.state.withLock { $0.cancelCode = 200 }
        for _ in 0..<3 { await store.load(key) }
        assertNotStarted(store, "cancelled later")
        XCTAssertEqual(TurnMac.state.withLock { $0.cancels }, 3)
    }

    /// The first request arrived and only its answer was lost, so the second one gets 410.
    func testClaimedTurnIsReadAndNotCancelled() async {
        let store = open(states: ["open", "done"], faults: [.answerLost])
        await send(store)
        XCTAssertEqual(store.reading.count, 1)
        await store.follow(key, pause: .milliseconds(5))
        XCTAssertEqual(store.messages[key]?.last?.text, "All done.")
        XCTAssertNil(store.errors[key])
        let mac = TurnMac.state.withLock { $0 }
        XCTAssertEqual([mac.posts, mac.streams, mac.cancels], [1, 2, 0])
    }

    func testNoTryAfterALockTheCapOrWhileAway() async throws {
        let time = OSAllocatedUnfairLock(initialState: 1000.0)
        let clock = SignInClock(continuous: { time.withLock { $0 } }, wall: { Date(timeIntervalSince1970: time.withLock { $0 }) })
        let steps: [(String, @MainActor (ChatStore) -> Void)] = [
            ("lock", { $0.api.session.close(); $0.close() }),
            ("cap", { _ in time.withLock { $0 += SignInWindow.cap } }),
            ("away", { $0.api.session.authority.enteredBackground() }),
        ]
        for (name, step) in steps {
            TurnMac.state.withLock { $0 = .init(states: ["done"], faults: Array(repeating: .status(503), count: 4)) }
            let box = DraftBox()
            let store = newStore(pauses: Array(repeating: .milliseconds(300), count: 3), clock: clock, box: box)
            let sending = Task { await send(store) }
            for _ in 0..<200 where TurnMac.state.withLock({ $0.streams }) == 0 { try await Task.sleep(for: .milliseconds(5)) }
            try await Task.sleep(for: .milliseconds(100)) // The refusal is in; the store waits for its second try.
            step(store)
            await sending.value
            XCTAssertEqual(TurnMac.state.withLock { $0.streams }, 1, name)

            // The next session still knows that the turn never started.
            let later = newStore(clock: clock, box: box)
            for _ in 0..<2 { await later.load(key) }
            assertNotStarted(later, name)
            XCTAssertEqual(TurnMac.state.withLock { [$0.streams, $0.cancels] }, [1, 1], name)
        }
    }

    /// As after an unlock: a new store finds the turn that ran at the lock.
    func testOpenTurnIsReadUntilItsReplyIsSaved() async {
        let store = open(states: ["open", "done"])
        await store.follow(key, pause: .milliseconds(5))
        XCTAssertEqual(store.messages[key]?.last?.text, "All done.")
        XCTAssertEqual(TurnMac.state.withLock { $0.reads }, 2)
        await store.follow(key, pause: .milliseconds(5))
        XCTAssertEqual(TurnMac.state.withLock { $0.reads }, 3, "a finished thread is read once")
    }

    func testFollowEndsAtItsLimit() async {
        let store = open(states: ["open"])
        await store.follow(key, pause: .milliseconds(5), limit: .milliseconds(60))
        XCTAssertGreaterThan(TurnMac.state.withLock { $0.reads }, 1)
        store.close()
        let reads = TurnMac.state.withLock { $0.reads }
        await store.follow(key, pause: .milliseconds(5))
        XCTAssertEqual(TurnMac.state.withLock { $0.reads }, reads, "a locked store reads nothing")
    }
}
