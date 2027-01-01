import os
import CryptoKit
import Foundation
import XCTest
@testable import TrustyDesktop

private final class AttachmentTransport: URLProtocol, @unchecked Sendable {
    // Per-test turn endpoint receives both upload attempts in send order.
    static let calls = OSAllocatedUnfairLock(initialState: [URLRequest]())

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let path = request.url!.path
        var recorded = request
        if let input = request.httpBodyStream {
            input.open()
            defer { input.close() }
            var data = Data()
            var buffer = [UInt8](repeating: 0, count: 4096)
            while true {
                let n = input.read(&buffer, maxLength: buffer.count)
                if n <= 0 { break }
                data.append(contentsOf: buffer.prefix(n))
            }
            recorded.httpBody = data
        }
        let count = Self.calls.withLock { [recorded] calls in
            calls.append(recorded)
            return calls.filter { $0.url?.path == path }.count
        }
        var code = 200
        var type = "application/json"
        let text: String
        switch path {
        case let p where p.hasSuffix("/YQ"):
            text = #"{"id":"att_a","name":"a","size":1}"#
        case let p where p.hasSuffix("/Yg"):
            if count == 1 {
                code = 500
                text = #"{"error":"upload unavailable"}"#
            } else {
                text = #"{"id":"att_b","name":"b","size":1}"#
            }
        case let p where p.hasSuffix("/aW1hZ2UuanBn"): // image.jpg
            text = #"{"id":"att_c","name":"image.jpg","size":1}"#
        case let p where p.hasSuffix("/threads"):
            text = #"{"id":"t","assistant":"izzie","name":"Test","project":"Inbox"}"#
        case let p where p.hasSuffix("/chat/turn"):
            text = #"{"turn_id":"turn_t","thread":{"id":"t","assistant":"izzie","name":"Test","project":"Inbox"}}"#
        case let p where p.hasSuffix("/stream/turn_t"):
            type = "text/event-stream"
            text = "event: chunk\ndata: {\"text\":\"Hello\"}\n\nevent: chunk\ndata: {\"text\":\" Marin\"}\n\nevent: done\ndata: {}\n\n"
        default:
            code = 404
            text = "{}"
        }
        let response = HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: "HTTP/1.1",
                                       headerFields: ["Content-Type": type])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

@MainActor final class AttachmentTests: XCTestCase {
    func testRetryKeepsDraftAndReusesOnlyItsSuccessfulUploads() async throws {
        AttachmentTransport.calls.withLock { $0.removeAll() }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [AttachmentTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "test", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: configuration)
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        let key = ThreadKey(assistant: "izzie", thread: "t")
        let other = ThreadKey(assistant: "izzie", thread: "s")
        let files = [DraftAttachment(name: "a", data: Data([0x61])), DraftAttachment(name: "b", data: Data([0x62]))]
        store.messages[key] = []
        store.drafts[key] = "Look here"
        store.addAttachments(files, to: key)
        store.addAttachments([.init(name: "other", data: Data([0x63]))], to: other)

        await store.send(key)
        XCTAssertNil(store.latestCompletedTurn[key])
        XCTAssertEqual(store.errors[key], "upload unavailable")
        XCTAssertEqual(store.attachments[key]?.map(\.id), files.map(\.id))
        XCTAssertEqual(store.drafts[key], "Look here")
        await store.send(key)
        XCTAssertEqual(store.latestCompletedTurn[key], "turn_t")
        XCTAssertEqual(store.messages[key]?.last?.text, "Hello Marin")
        XCTAssertNil(store.errors[key])
        XCTAssertEqual(store.attachments[key]?.count, 0)
        XCTAssertEqual(store.drafts[key], "")
        XCTAssertEqual(store.attachments[other]?.map(\.name), ["other"])
        XCTAssertEqual(store.messages[key]?.first?.attachmentNames, ["a", "b"])
        let calls = AttachmentTransport.calls.withLock { $0 }
        XCTAssertEqual(calls.map { $0.url!.lastPathComponent }, ["YQ", "Yg", "Yg", "turn", "turn_t", "t"])
        XCTAssertTrue(calls.allSatisfy { $0.value(forHTTPHeaderField: "X-TA-Signature") != nil })
        XCTAssertEqual(calls[0].httpBody, files[0].data)
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: XCTUnwrap(calls[3].httpBody)) as? [String: Any])
        XCTAssertEqual(json["attachments"] as? [String], ["att_a", "att_b"])
        XCTAssertEqual(json["text"] as? String, "Look here")
        XCTAssertEqual(json["thread_id"] as? String, "t")
    }

    /// #14329: no name is no reason to refuse a file.
    func testAnItemWithoutANameAttachesAndSends() async throws {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [AttachmentTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "unnamed", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: configuration)
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        let key = ThreadKey(assistant: "izzie", thread: "t")
        store.messages[key] = []
        store.drafts[key] = "Look here"
        store.addAttachments([.init(name: "", data: Data([0x61]), type: .jpeg)], to: key)
        XCTAssertNil(store.errors[key])
        XCTAssertEqual(store.attachments[key]?.count, 1)
        await store.send(key)
        XCTAssertNil(store.errors[key])
        XCTAssertEqual(store.messages[key]?.first?.attachmentNames, ["image.jpg"])
        XCTAssertEqual(store.messages[key]?.first?.attachmentNames.map { AttachmentKind.label(name: $0) }, ["Image attachment"])
    }

    func testNewRootCanSendBeforeItsFirstHistoryRefresh() async throws {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [AttachmentTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "new-chat", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: configuration)
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        await store.create("izzie")
        let key = try XCTUnwrap(store.selection)
        store.drafts[key] = "First message"
        await store.send(key)
        XCTAssertEqual(store.messages[key]?.last?.text, "Hello Marin")

        let branch = ChatStore(api: .init(session: session))
        await branch.create("izzie", branch: ("parent", "turn"))
        XCTAssertNil(branch.messages[try XCTUnwrap(branch.selection)])
    }

    func testVoiceTurnAppearsOnceAndPreservesTypedDraft() async throws {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [AttachmentTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "voice-test", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: configuration)
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        let key = ThreadKey(assistant: "izzie", thread: "t")
        store.messages[key] = []
        store.drafts[key] = "My typed draft"
        await store.send(key, voiceText: "My complete spoken turn")
        XCTAssertEqual(store.messages[key]?.filter(\.fromUser).map(\.text), ["My complete spoken turn"])
        XCTAssertEqual(store.drafts[key], "My typed draft")
    }

    /// #14811: a box typed by hand goes typed; heard words, or a box with dictated words, even edited, go spoken.
    func testATurnCarriesTypedOrSpokenAsItWasGiven() async throws {
        AttachmentTransport.calls.withLock { $0.removeAll() }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [AttachmentTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "input-mark", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: configuration)
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        let key = ThreadKey(assistant: "izzie", thread: "t")
        store.messages[key] = []
        store.drafts[key] = "yes"
        await store.send(key)
        await store.send(key, voiceText: "yes")
        store.draftBox.append("yeah", to: key)
        store.drafts[key] = "yes" // the owner types over the dictated word
        await store.send(key)
        store.drafts[key] = "yes" // the send emptied the box, so this one is typed
        await store.send(key)
        let turns = AttachmentTransport.calls.withLock { $0 }.filter { $0.url?.lastPathComponent == "turn" }
        let marks = try turns.map { turn in
            try XCTUnwrap(JSONSerialization.jsonObject(with: XCTUnwrap(turn.httpBody)) as? [String: Any])["input"] as? String
        }
        XCTAssertEqual(marks, ["typed", "spoken", "spoken", "typed"])
    }

    /// #14811: the box is spoken from its first dictated words until it is empty again.
    func testTheBoxIsSpokenFromDictationUntilItIsEmpty() {
        let box = DraftBox()
        let key = ThreadKey(assistant: "izzie", thread: "t")
        let other = ThreadKey(assistant: "izzie", thread: "s")
        box.noteDictated(key)
        XCTAssertEqual(box.input(of: key, voice: false), .typed, "an empty box notes nothing")
        box.drafts[key] = "typed"
        box.append(" ", to: key)
        XCTAssertEqual(box.input(of: key, voice: false), .typed, "no words heard")
        XCTAssertEqual(box.input(of: key, voice: true), .spoken)
        box.append("heard", to: key)
        box.drafts[other] = "typed elsewhere"
        XCTAssertEqual(box.input(of: key, voice: false), .spoken)
        XCTAssertEqual(box.input(of: other, voice: false), .typed)
        box.drafts[key] = "typed over"
        XCTAssertEqual(box.input(of: key, voice: false), .spoken, "an edit cannot tell which words were heard")
        box.drafts[key] = " \n"
        box.drafts[key] = "yes"
        XCTAssertEqual(box.input(of: key, voice: false), .typed)
        box.append("heard", to: key)
        box.discard(key)
        box.drafts[key] = "yes"
        XCTAssertEqual(box.input(of: key, voice: false), .typed)
    }

    func testSavedNamesAndOlderThreadHistory() throws {
        let json = #"[{"turn_id":"1","text":"Read this","reply":"","attachments":[{"id":"a","name":"file.pdf","size":5}]},{"turn_id":"2","text":"Hi","reply":"Hello"}]"#
        let turns = try JSONDecoder().decode([SavedTurn].self, from: Data(json.utf8))
        XCTAssertEqual(turns.map { $0.messages[0].attachmentNames }, [["file.pdf"], []])
    }
}
