import AppKit
import XCTest
@testable import TrustyDesktop

@MainActor final class RequestBadgeTests: XCTestCase {
    func testDockBadgeCountsRequestsAcrossAssistantsAndClearsOnAnswer() async throws {
        let session = NativeSession(port: 1, signer: .init(), challenge: "test", process: Process(),
                                    input: Pipe().fileHandleForWriting)
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        func row(_ agent: String, _ pending: Bool?) -> ThreadItem {
            ThreadItem(id: "thread", assistant: agent, name: "Fixture", project: "Fixture",
                       needs_user_input: pending, parent: nil)
        }
        try await store.applyRequestBadges([row("izzie", true), row("researcher", true), row("legacy", nil)])
        XCTAssertEqual(NSApplication.shared.dockTile.badgeLabel, "2")
        XCTAssertEqual(store.needsInput.count, 2)
        try await store.applyRequestBadges([row("izzie", false), row("researcher", true)])
        XCTAssertEqual(NSApplication.shared.dockTile.badgeLabel, "1")
        try await store.applyRequestBadges([])
        XCTAssertNil(NSApplication.shared.dockTile.badgeLabel)
    }
}
