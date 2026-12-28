import Foundation
import XCTest
import os
@testable import TrustyDesktop

/// A Mac that accepts one turn, sends `stream` and answers each history read with the next of `states`.
private final class TurnMac: URLProtocol, @unchecked Sendable {
    struct State: Sendable {
        var stream = ""
        var streamCode = 200
        /// The last one repeats.
        var states: [String] = []
        var posts = 0, streams = 0, reads = 0
    }
    static let state = OSAllocatedUnfairLock(initialState: State())
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        let path = request.url!.path
        let (type, text) = Self.state.withLock { state -> (String, String) in
            if path.hasSuffix("/chat/turn") {
                state.posts += 1
                return ("application/json", #"{"turn_id":"v","thread":{"id":"t","assistant":"sample","name":"Test","project":"Inbox"}}"#)
            }
            if path.hasSuffix("/stream/v") {
                state.streams += 1
                return ("text/event-stream", state.stream)
            }
            let turn = state.states[min(state.reads, state.states.count - 1)]
            state.reads += 1
            let reply = turn == "done" ? "All done." : ""
            return ("application/json", #"{"turns":[{"turn_id":"v","text":"Hello","reply":"\#(reply)","state":"\#(turn)"}]}"#)
        }
        let code = path.hasSuffix("/stream/v") ? Self.state.withLock { $0.streamCode } : 200
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: "HTTP/1.1",
                                                              headerFields: ["Content-Type": type])!, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

@MainActor final class OpenTurnsTests: XCTestCase {
    private let key = ThreadKey(assistant: "sample", thread: "t")

    private func open(stream: String = "", states: [String]) -> ChatStore {
        TurnMac.state.withLock { $0 = .init(stream: stream, states: states) }
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [TurnMac.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "open", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: config)
        let store = ChatStore(api: ChatAPI(session: session))
        store.selection = key
        return store
    }

    func testLostStreamIsReadAgainAndAFailedTurnIsNot() async throws {
        let cut = "event: chunk\ndata: {\"text\":\"Work\"}\n\n"
        let store = open(stream: cut,states: ["open", "open", "done"])
        store.messages[key] = []
        store.drafts[key] = "Hello"
        await store.send(key)
        XCTAssertEqual(store.reading.count, 1, "the view reads again")
        await store.follow(key, pause: .milliseconds(5))
        XCTAssertEqual(store.messages[key]?.last?.text, "All done.")
        XCTAssertNil(store.errors[key])
        let mac = TurnMac.state.withLock { $0 }
        XCTAssertEqual([mac.posts, mac.streams, mac.reads], [1, 1, 3], "the message and its stream go once")

        let failed = open(stream: "event: failure\ndata: {\"error\":\"No model\"}\n\n", states: ["failed"])
        failed.messages[key] = []
        failed.drafts[key] = "Hello"
        await failed.send(key)
        XCTAssertEqual(failed.errors[key], "No model")
        XCTAssertEqual(failed.reading.count, 0)
    }

    /// The Mac took the turn and could not open its stream.
    func testStreamThatDoesNotOpenIsReadAgain() async throws {
        for code in [502, 503] {
            let store = open(states: ["open", "done"])
            TurnMac.state.withLock { $0.streamCode = code }
            store.messages[key] = []
            store.drafts[key] = "Hello"
            await store.send(key)
            XCTAssertEqual(store.reading.count, 1, "HTTP \(code)")
            await store.follow(key, pause: .milliseconds(5))
            XCTAssertEqual(store.messages[key]?.last?.text, "All done.")
            XCTAssertEqual(TurnMac.state.withLock { [$0.posts, $0.streams] }, [1, 1], "nothing is sent twice")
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
