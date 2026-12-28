import SwiftUI
import XCTest
import os
#if os(iOS)
@testable import Trusty
#else
@testable import TrustyDesktop
#endif

/// Answers every request with the thread in `thread` and keeps the paths.
private final class PostServer: URLProtocol, @unchecked Sendable {
    static let thread = OSAllocatedUnfairLock(initialState: "{}")
    static let paths = OSAllocatedUnfairLock(initialState: [String]())
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        Self.paths.withLock { [path = request.url!.path] in $0.append(path) }
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!,
                            cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(Self.thread.withLock { $0 }.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
}

/// #14492: a scheduled run and an answer of the Architect show in the conversation, labelled, on the Mac and the phone.
@MainActor final class PostedMessageTests: XCTestCase {
    /// 1798380000 is 2026-12-27T14:00:00Z.
    private static let turns = #"[{"turn_id":"t1","text":"Ask the Architect","reply":"Sent.","state":"done","at":1798380000},{"turn_id":"t2","text":"Thanks","reply":"You are welcome.","state":"done","at":1798383600}]"#
    private static let architect = #"{"at":"2026-12-27T14:03:11+00:00","answer":"Yes.\n**Merge** it.","architect":true}"#
    private static let check = #"{"at":"2026-12-27T14:10:00.123456789+00:00","answer":"Two new posts.","plan":"p1","check":{"title":"New post","failed":false}}"#
    private static func body(_ scheduled: String, turns: String = turns) -> String { #"{"id":"t","turns":\#(turns),"scheduled":\#(scheduled)}"# }
    private func history(_ text: String) throws -> ChatAPI.History { try JSONDecoder().decode(ChatAPI.History.self, from: Data(text.utf8)) }
    private func posts(_ scheduled: String) throws -> [Message] { try history(Self.body(scheduled)).messages.filter { $0.posted != nil } }

    func testEachKindSaysWhoseTextItIs() throws {
        for (entry, label) in [(Self.architect, "Answer from the Architect"), (Self.check, "Routine check · New post"),
                               (#"{"at":"2026-12-27T14:10:00Z","answer":"x","plan":"p1","check":{"title":"New post","failed":true}}"#, "Routine check failed · New post"),
                               (#"{"at":"2026-12-27T14:10:00Z","answer":"x","plan":"p1"}"#, "Scheduled task"),
                               (#"{"at":"2026-12-27T14:10:00Z","answer":"x","new_kind":{"a":1}}"#, "Automatic message")] {
            let shown = try posts("[\(entry)]")
            XCTAssertEqual(shown.map(\.posted), [label])
            XCTAssertNotNil(shown.first?.submittedAt, label)
        }
        XCTAssertEqual(try posts("[\(Self.architect)]").first?.text, "Yes.\n**Merge** it.")
    }

    func testAPostIsNeverTheOwnersWordsAndNoReplyToRateForkOrAnswer() throws {
        let block = "```ta-request\\n{\\\"id\\\":\\\"a\\\",\\\"question\\\":\\\"Q\\\"}\\n```"
        for post in try posts(#"[\#(Self.architect),\#(Self.check),{"answer":"\#(block)","request":{"id":"a"}}]"#) {
            XCTAssertFalse(post.fromUser)
            XCTAssertNil(post.replyTurnID, "no rating, fork, speech or question")
            XCTAssertNil(post.request)
            XCTAssertNil(post.submissionLabel, "nobody submitted it")
        }
        // Both apps draw a post before and apart from a reply, whose text alone can become a question card.
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        for file in ["Sources/TrustyDesktop/TrustyDesktop.swift", "iPhone/Views/TrustyPhone.swift"] {
            let code = try String(contentsOf: root.appending(path: file), encoding: .utf8)
            let post = try XCTUnwrap(code.range(of: "else if let label = message.posted {"), file)
            let reply = try XCTUnwrap(code.range(of: "ReplyBody(message: message"), file)
            XCTAssertLessThan(post.lowerBound, reply.lowerBound, file)
        }
    }

    func testAPostStandsWhereItCame() throws {
        let undated = #"{"at":"soon","answer":"Undated.","plan":"p1"}"#
        let later = #"{"at":"2026-12-28T09:00:00Z","answer":"Later.","plan":"p1"}"#
        let rows = try history(Self.body("[\(undated),\(later),\(Self.check),\(Self.architect),\(Self.architect)]")).messages
        XCTAssertEqual(rows.map(\.text), ["Ask the Architect", "Sent.", "Yes.\n**Merge** it.", "Yes.\n**Merge** it.", "Two new posts.",
                                          "Thanks", "You are welcome.", "Later.", "Undated."])
        XCTAssertEqual(Set(rows.map(\.id)).count, rows.count, "two answers in one second are two rows")
        let alone = try history(Self.body("[\(Self.check)]", turns: "[]")).messages
        XCTAssertEqual(alone.map(\.text), ["Two new posts."], "a conversation without a turn")
    }

    func testAnOlderServerAndAnUnreadableEntryNeverCostTheConversation() throws {
        for text in [#"{"turns":\#(Self.turns)}"#, Self.body("null"), Self.body("[]")] {
            XCTAssertEqual(try history(text).messages.count, 4)
        }
        for scheduled in [#"[7,null,{"at":5},{"answer":" ","architect":"yes"}]"#, #"{"answer":"x"}"#] {
            let rows = try history(Self.body(scheduled)).messages
            let shown = rows.filter { $0.posted != nil }
            XCTAssertEqual(rows.count, 4 + shown.count, "every turn is there")
            XCTAssertEqual(shown.count, scheduled.hasPrefix("[") ? 4 : 1)
            XCTAssertTrue(shown.allSatisfy { $0.text == SavedPost.unreadable && $0.posted == "Automatic message" }, scheduled)
        }
        let old = try JSONDecoder().decode(Message.self, from: Data(#"{"id":"a","fromUser":false,"text":"x","attachmentNames":[],"steps":[]}"#.utf8))
        XCTAssertNil(old.posted, "a conversation cached by the app before this one")
        let post = try XCTUnwrap(try posts("[\(Self.architect)]").first)
        XCTAssertEqual(try JSONDecoder().decode(Message.self, from: JSONEncoder().encode(post)).posted, "Answer from the Architect")
    }

    func testAnOpenedConversationShowsItsPostsAndSpeaksNone() async throws {
        let store = try await loaded("[\(Self.architect)]", turns: #"[{"turn_id":"t1","text":"Ask the Architect","reply":"Sent.","state":"done","at":1798380000}]"#)
        XCTAssertEqual(store.messages[Self.key]?.last?.posted, "Answer from the Architect")
        XCTAssertNil(store.completedSpeechTurn[Self.key])
        XCTAssertNil(store.latestCompletedTurn[Self.key])
        XCTAssertNil(store.streamingReplyText[Self.key])
        XCTAssertEqual(PostServer.paths.withLock { $0 }, ["/api/assistants/sample/threads/t"], "one read, nothing sent")
    }

    /// The real rows of each app. Writes `<device>-posts-<look>.png` into `TA_POSTED_PICTURES`, when it is set.
    func testPicturesOfAConversationWithPosts() async throws {
        let failed = #"{"at":"2026-12-27T14:20:00Z","answer":"This check failed: no connection.","plan":"p2","check":{"title":"Mail","failed":true}}"#
        let store = try await loaded("[\(Self.architect),\(Self.check),\(failed),{\"new\":1}]", turns: Self.turns)
        let messages = try XCTUnwrap(store.messages[Self.key])
        for dark in [false, true] {
            #if os(iOS)
            let width: CGFloat = UIDevice.current.userInterfaceIdiom == .pad ? 820 : 390
            let device = UIDevice.current.userInterfaceIdiom == .pad ? "ipad" : "iphone"
            let page = VStack(alignment: .leading, spacing: 24) {
                ForEach(messages) { PhoneMessage(store: store, threadKey: Self.key, message: $0, streaming: false, canBranch: true, branch: {}) }
            }.padding(24)
            #else
            let width: CGFloat = 820, device = "mac"
            let page = Transcript(messages: messages, store: store, key: Self.key, pointSize: DesktopText.pointSize(step: 0),
                                  speech: ReplySpeech(), autoRead: true).frame(height: 1000)
            #endif
            let shown = try ReplyWindow(page.frame(width: width).foregroundStyle(Foundry.text).tint(Foundry.accent).background(Foundry.canvas),
                                        width: width, dark: dark)
            defer { shown.close() }
            let image = try shown.image()
            XCTAssertGreaterThan(image.height, 600)
            #if os(iOS)
            let png = try XCTUnwrap(UIImage(cgImage: image).pngData())
            #else
            let png = try XCTUnwrap(NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]))
            #endif
            guard let folder = ProcessInfo.processInfo.environment["TA_POSTED_PICTURES"] else { continue }
            try png.write(to: URL(filePath: folder).appending(path: "\(device)-posts-\(dark ? "dark" : "light").png"))
        }
    }

    private static let key = ThreadKey(assistant: "sample", thread: "t")
    private func loaded(_ scheduled: String, turns: String) async throws -> ChatStore {
        let thread = Self.body(scheduled, turns: turns)
        PostServer.thread.withLock { $0 = thread }
        PostServer.paths.withLock { $0 = [] }
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [PostServer.self]
        #if os(iOS)
        let session = NativeSession(key: .simulator(.init()), base: URL(string: "https://fixture.invalid/api")!, challenge: "posts", configuration: config)
        #else
        let session = NativeSession(port: 1, signer: .init(), challenge: "posts", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: config)
        #endif
        addTeardownBlock { @MainActor in
            #if os(iOS)
            session.transport.invalidateAndCancel()
            #else
            session.close()
            #endif
        }
        let store = ChatStore(api: .init(session: session))
        store.selection = Self.key
        await store.load(Self.key)
        XCTAssertNil(store.errors[Self.key])
        return store
    }
}
