import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

/// The console's memory answers, shaped as `crates/trusty-console/tests/assistants_memory.rs`
/// and `trusty-assistants/src/settings/memory.rs` serve them. Fixtures only: no live service.
private enum MemoryFixture {
    static let drawer = "7b0c1f2e-0000-4000-8000-000000000001"
    static let row = #"{"drawer_id":"\#(drawer)","preview":"Prefers short replies","created_at":"2026-12-01T10:00:00+00:00","drawer_type":"fact","tags":["style"]}"#
    static func list(_ instance: String = "izzie", state: String = "ok", rows: [String]? = nil) -> String {
        #"{"instance":"\#(instance)","palace":"p","state":"\#(state)","limit":200,"drawers":[\#((rows ?? [row]).joined(separator: ","))]}"#
    }
    static let one = #"{"instance":"izzie","palace":"p","drawer":{"drawer_id":"\#(drawer)","content":"Prefers short replies, in full","created_at":"2026-12-01T10:00:00+00:00","drawer_type":"fact","tags":[],"fact_key":null,"expires_at":null}}"#
    static func decode(_ text: String) throws -> MemoryList {
        try JSONDecoder().decode(MemoryList.self, from: Data(text.utf8))
    }
}

/// Answers the two memory GETs for izzie, a `palace_missing` 404 for nobody, and records
/// every request's method and path.
private final class MemoryTransport: URLProtocol, @unchecked Sendable {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var log: [String] = []
    static var seen: [String] { lock.withLock { log } }
    static func reset() { lock.withLock { log = [] } }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        let url = request.url!
        let method = request.httpMethod ?? "GET"
        Self.lock.withLock { Self.log.append(method + " " + url.path) }
        let prefix = "/api/console/assistants/"
        let (status, body): (Int, String) = switch (method, url.path) {
        case ("GET", prefix + "izzie/memory"): (200, MemoryFixture.list())
        case ("GET", prefix + "izzie/memory/" + MemoryFixture.drawer): (200, MemoryFixture.one)
        case ("GET", prefix + "nobody/memory"):
            (404, #"{"error":"palace_missing: no palace yet","kind":"palace_missing","instance":"nobody"}"#)
        default: (404, "")
        }
        let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
}

/// Fails every request, as an unreachable service does.
private final class OfflineTransport: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() { client?.urlProtocol(self, didFailWithError: URLError(.cannotConnectToHost)) }
}

/// Never answers, as a service that has not replied yet.
private final class UnansweredTransport: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {}
    override func stopLoading() {}
}

/// #14672: Settings > Assistants lists every assistant and each section says what it read.
@MainActor final class AssistantSettingsTests: XCTestCase {
    private static func session(_ transport: URLProtocol.Type) -> NativeSession {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [transport]
        return NativeSession(port: 1, signer: .init(), challenge: "test", process: Process(),
                             input: Pipe().fileHandleForWriting, configuration: config)
    }

    func testDirectoryStatesStayDistinct() async {
        XCTAssertEqual(AssistantDirectoryState.of(assistants: [], loaded: false, error: nil), .loading)
        XCTAssertEqual(AssistantDirectoryState.of(assistants: [], loaded: true, error: nil), .empty)
        XCTAssertEqual(AssistantDirectoryState.of(assistants: [], loaded: true, error: "offline"), .failed("offline"))
        XCTAssertEqual(AssistantDirectoryState.of(assistants: ["izzie", "cto-assistant", "assistant"], loaded: true, error: "offline"),
                       .listed(["assistant", "cto-assistant", "izzie"]), "every assistant, even beside an error")

        // The store marks the directory loaded after a failure too: that read is an error, not an empty list.
        let session = Self.session(OfflineTransport.self)
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        await store.loadDirectory()
        XCTAssertTrue(store.loaded)
        XCTAssertNotNil(store.directoryError)
        guard case .failed = AssistantDirectoryState.of(assistants: store.assistants, loaded: store.loaded,
                                                        error: store.directoryError) else {
            return XCTFail("A failed directory read showed as empty")
        }
    }

    /// A load cancelled before any answer (the refresh restarts it) is still loading, not empty.
    func testACancelledDirectoryLoadIsStillLoading() async {
        let session = Self.session(UnansweredTransport.self)
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        let load = Task { await store.loadDirectory() }
        load.cancel()
        await load.value
        XCTAssertFalse(store.loaded, "a cancelled load counted as an answer")
        XCTAssertNil(store.directoryError)
        XCTAssertEqual(AssistantDirectoryState.of(assistants: store.assistants, loaded: store.loaded,
                                                  error: store.directoryError), .loading)
    }

    func testSectionsSayWhyTheyAreUnavailable() {
        let notServed: [AssistantSection] = [.instructions, .channels, .connectors, .skills]
        XCTAssertEqual(AssistantSection.allCases.filter { $0.source == .notServed }, notServed)
        for section in notServed {
            XCTAssertEqual(section.subtitle, "Unavailable: the Trusty service doesn’t provide this yet")
            XCTAssertTrue(section.unavailable(for: "izzie").contains("Trusty service doesn’t provide it yet"))
        }
        XCTAssertEqual(AssistantSection.memory.source, .service)
        XCTAssertEqual(AssistantSection.memory.subtitle, AssistantSection.memory.presentation.1)
        XCTAssertEqual(AssistantSection.hooks.source, .notRead)
        let hooks = AssistantSection.hooks.subtitle + " " + AssistantSection.hooks.unavailable(for: "izzie")
        XCTAssertTrue(hooks.contains("can’t say whether izzie has any"), hooks)
        XCTAssertFalse(hooks.contains("no automations"), "Hooks claimed a list it never read")
        let subtitles = Set(AssistantSection.allCases.map(\.subtitle))
        XCTAssertFalse(subtitles.contains("Not available"))
        XCTAssertEqual(subtitles.count, 3, "served, not served and not read look different")
    }

    func testMemoryListDecodesTheConsoleShape() throws {
        let list = try MemoryFixture.decode(MemoryFixture.list()).checked("izzie")
        XCTAssertEqual(list.drawers.map(\.drawer_id), [MemoryFixture.drawer])
        XCTAssertEqual(list.drawers.first?.preview, "Prefers short replies")
        XCTAssertEqual(list.drawers.first?.tags, ["style"])
        XCTAssertEqual(MemoryPage(list), .listed(list.drawers, truncated: false))
        let bare = #"{"drawer_id":"\#(MemoryFixture.drawer)","preview":"x","created_at":null,"drawer_type":null,"tags":null}"#
        let cut = try MemoryFixture.decode(MemoryFixture.list(state: "truncated", rows: [bare])).checked("izzie")
        XCTAssertEqual(MemoryPage(cut), .listed(cut.drawers, truncated: true))
        let empty = try MemoryFixture.decode(MemoryFixture.list(state: "empty", rows: [])).checked("izzie")
        XCTAssertEqual(MemoryPage(empty), .empty)
        XCTAssertEqual(MemoryBrowser.detail("fact", nil, ["style", "tone"]), "fact · style, tone")
        // The proposed `revision`/`entries` shape the app decoded before is not the console's.
        XCTAssertThrowsError(try MemoryFixture.decode(#"{"instance":"izzie","revision":"v1","entries":[]}"#))
    }

    func testMemoryListRefusesInconsistentAnswers() throws {
        let row = MemoryFixture.row
        for (text, why) in [(MemoryFixture.list("other"), "another assistant"),
                            (MemoryFixture.list(state: "ok", rows: []), "ok without rows"),
                            (MemoryFixture.list(state: "empty"), "empty with rows"),
                            (MemoryFixture.list(state: "partial"), "an unknown state"),
                            (MemoryFixture.list(rows: [row, row]), "a repeated drawer"),
                            (MemoryFixture.list(rows: [row.replacingOccurrences(of: MemoryFixture.drawer, with: "nope")]), "a bad ID")] {
            XCTAssertThrowsError(try MemoryFixture.decode(text).checked("izzie"), why)
        }
    }

    func testMemoryPageStates() async {
        let failed = await MemoryPage.load { throw ChatError("Memory isn’t answering.") }
        XCTAssertEqual(failed, .failed("Memory isn’t answering."))
        let loaded = await MemoryPage.load { try MemoryFixture.decode(MemoryFixture.list(state: "empty", rows: [])) }
        XCTAssertEqual(loaded, .empty)
        XCTAssertNotEqual(MemoryPage.loading, .empty)
        for (kind, words) in [("palace_missing", "no memory palace"), ("unavailable", "Try again"), ("timeout", "Try again"),
                              ("not_found", "no longer available"), ("palace_refused", "own"), ("ta_failed", "couldn’t read")] {
            let issue = ChatAPI.settingsIssue(["izzie", "memory"], status: 503, data: Data(#"{"kind":"\#(kind)"}"#.utf8))
            XCTAssertTrue(issue?.contains(words) == true, kind)
        }
        XCTAssertTrue(ChatAPI.settingsIssue(["izzie", "memory"], status: 404, data: Data())?.contains("Update") == true)
    }

    /// The page reads memory once: showing the answer must not start another read.
    /// A view test: the loop was in how SwiftUI attached `.task` to each branch of a `Group`.
    func testMemoryPageReadsOnceAndKeepsItsAnswer() async throws {
        _ = NSApplication.shared
        MemoryTransport.reset()
        let session = Self.session(MemoryTransport.self)
        defer { session.close() }
        let host = NSHostingView(rootView: MemoryBrowser(api: ChatAPI(session: session), name: "izzie")
            .frame(width: 500, height: 400))
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 500, height: 400),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        window.alphaValue = 0
        window.orderBack(nil)
        defer { window.orderOut(nil); window.contentView = nil }
        for _ in 0..<25 {
            try await Task.sleep(for: .milliseconds(20))
            host.layoutSubtreeIfNeeded()
        }
        XCTAssertEqual(MemoryTransport.seen, ["GET /api/console/assistants/izzie/memory"])
    }

    /// Viewing reads memory with the two GETs alone: no request writes configuration.
    func testMemoryReadsUseOnlyTheTwoGETRoutes() async throws {
        MemoryTransport.reset()
        let session = Self.session(MemoryTransport.self)
        defer { session.close() }
        let api = ChatAPI(session: session)
        let list = try await api.memory("izzie")
        let drawer = try await api.memoryDrawer("izzie", id: try XCTUnwrap(list.drawers.first?.drawer_id))
        XCTAssertEqual(drawer.content, "Prefers short replies, in full")
        do {
            _ = try await api.memoryDrawer("izzie", id: "../project")
            XCTFail("Read a memory without a drawer ID")
        } catch { XCTAssertTrue(error.localizedDescription.contains("listed")) }
        do {
            _ = try await api.memory("nobody")
            XCTFail("A missing palace read as a list")
        } catch { XCTAssertTrue(error.localizedDescription.contains("no memory palace")) }
        XCTAssertEqual(MemoryTransport.seen, ["GET /api/console/assistants/izzie/memory",
                                              "GET /api/console/assistants/izzie/memory/" + MemoryFixture.drawer,
                                              "GET /api/console/assistants/nobody/memory"])
    }
}
