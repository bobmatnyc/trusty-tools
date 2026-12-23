import CryptoKit
import Foundation
import XCTest
@testable import TrustyDesktop

private final class PendingChatRequest: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {}
    override func stopLoading() {}
}

@MainActor final class ConversationCacheTests: XCTestCase {
    func testReopeningShowsSavedTurnAndCanStartSendingWhileRefreshIsPending() async throws {
        let directory = URL.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let secret = SymmetricKey(size: .bits256)
        let cache = ConversationCache(identity: "enrolled", root: directory, key: secret)
        let thread = ThreadItem(id: "t", assistant: "izzie", name: "Trip", project: "Inbox", needs_user_input: nil, parent: nil)
        let json = #"{"turn_id":"r","text":"Hello","reply":"Working. All done.","result":"All done.","worked_ms":1720,"work":[{"kind":"tool","name":"Calendar"},{"kind":"delegation","agent":"Architect"}]}"#
        let turn = try JSONDecoder().decode(SavedTurn.self, from: Data(json.utf8))
        let project = WorkspaceProject(name: "Inbox", title: "Inbox project", path: nil)
        await cache.save(ConversationCache.Index(threads: [thread], assistants: ["izzie"], defaultAgent: "izzie", selection: thread.key, projects: [project]), version: 1)
        await cache.save(turn.messages, thread: thread.key, version: 2)
        await cache.save([Message](), thread: thread.key, version: 1)
        let other = ConversationCache(identity: "another enrollment", root: directory, key: secret)
        let otherRows = await other.read([Message].self, thread: thread.key)
        XCTAssertNil(otherRows)
        let files = try XCTUnwrap(FileManager.default.enumerator(at: directory, includingPropertiesForKeys: nil))
        for case let file as URL in files.allObjects where !file.hasDirectoryPath {
            XCTAssertNil(try Data(contentsOf: file).range(of: Data("All done.".utf8)))
        }

        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [PendingChatRequest.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "test", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: configuration)
        defer { session.close() }
        let reopened = ConversationCache(identity: "enrolled", root: directory, key: secret)
        let store = ChatStore(api: ChatAPI(session: session), cache: reopened)
        let directoryRefresh = Task { await store.loadDirectory() }
        defer { directoryRefresh.cancel() }
        for _ in 0..<100 where store.selection == nil { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(store.selection, thread.key)
        XCTAssertEqual(store.projects, [project])
        let historyRefresh = Task { await store.load(thread.key) }
        defer { historyRefresh.cancel() }
        for _ in 0..<100 where store.messages[thread.key] == nil { try await Task.sleep(for: .milliseconds(5)) }
        let reply = try XCTUnwrap(store.messages[thread.key]?.last)
        XCTAssertEqual(reply.text, "All done.")
        XCTAssertEqual(reply.workedMS, 1720)
        XCTAssertEqual(reply.steps.compactMap(\.label), ["Tool · Calendar", "Delegation · Architect"])

        store.drafts[thread.key] = "Next?"
        let send = Task { await store.send(thread.key) }
        for _ in 0..<100 where !store.busy.contains(thread.key) { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(store.phase[thread.key], .sending)
        await store.send(thread.key) // Duplicate submission returns while the first request remains pending.
        XCTAssertEqual(store.drafts[thread.key], "Next?")
        send.cancel()
        await send.value
        XCTAssertFalse(store.busy.contains(thread.key))
        directoryRefresh.cancel()
        historyRefresh.cancel()
        await directoryRefresh.value
        await historyRefresh.value
    }
}
