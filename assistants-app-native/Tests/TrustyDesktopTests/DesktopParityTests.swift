import Foundation
import XCTest
@testable import TrustyDesktop

final class DesktopParityTests: XCTestCase {
    private func row(_ id: String, _ agent: String, _ project: String, _ updated: Double) -> ThreadItem {
        ThreadItem(id: id, assistant: agent, name: id, project: project, needs_user_input: nil, parent: nil, updated: updated)
    }

    @MainActor func testSwitchRestoresThreadAndDoesNotBorrowAnotherAssistantsThread() async {
        let session = NativeSession(port: 1, signer: .init(), challenge: "test", process: Process(), input: Pipe().fileHandleForWriting)
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        store.assistants = ["alpha", "beta", "empty"]
        store.threads = [row("first", "alpha", "Notes", 3), row("second", "alpha", "Notes", 2), row("first", "beta", "Demo", 1)]
        store.selection = store.threads[1].key
        store.chooseAssistant("beta")
        XCTAssertEqual(store.selection, store.threads[2].key)
        store.chooseAssistant("empty")
        XCTAssertNil(store.selection)
        XCTAssertEqual(store.activeAssistant, "empty")
        store.chooseAssistant("alpha")
        XCTAssertEqual(store.selection, store.threads[1].key)
    }

    func testSorts() {
        let rows = [row("A10", "a", "Z", 2), row("A2", "a", "B", 1), row("B", "a", "A", 3)]
        XCTAssertEqual(rows.sorted(by: ThreadOrder.name.precedes).map(\.id), ["A2", "A10", "B"])
        XCTAssertEqual(rows.sorted(by: ThreadOrder.modified.precedes).map(\.id), ["B", "A10", "A2"])
        XCTAssertEqual(rows.sorted(by: ThreadOrder.project.precedes).map(\.id), ["B", "A2", "A10"])
    }

    func testPeriodsAndTotals() {
        XCTAssertEqual(UsageReport.Period.week.key("2027-01-03"), "2026-12-28")
        XCTAssertEqual(UsageReport.Period.week.key("2027-01-04"), "2027-01-04")
        XCTAssertEqual(UsageReport.Period.month.key("2027-01-04"), "2027-01")
        let item = UsageReport.Row(day: "2027-01-04", assistant: "a", thread: "b", title: "t", requests: 1, tokens: 25, nanos: 500_000_000, unpriced: 0)
        let result = UsageReport.amounts([item, item])
        XCTAssertTrue(result.contains("2 calls · 50 tokens"))
        XCTAssertTrue(result.contains("1.00"))
    }

    // See #12453: `unmetered` is optional, so the older /api/usage shape still decodes.
    func testUsageDecodesWithAndWithoutUnmetered() throws {
        let base = #"{"assistants":{"a":"Alpha"},"rows":[],"zone":"UTC","excluded":0,"missing":[]"#
        let older = try JSONDecoder().decode(UsageReport.self, from: Data((base + "}").utf8))
        XCTAssertNil(older.unmetered)
        XCTAssertNil(older.unmeteredNotice)
        let none = try JSONDecoder().decode(UsageReport.self, from: Data((base + #","unmetered":0}"#).utf8))
        XCTAssertNil(none.unmeteredNotice)
        let one = try JSONDecoder().decode(UsageReport.self, from: Data((base + #","unmetered":1}"#).utf8))
        XCTAssertEqual(one.unmeteredNotice, "1 request was not recorded, so costs are incomplete.")
        let newer = try JSONDecoder().decode(UsageReport.self, from: Data((base + #","unmetered":3}"#).utf8))
        XCTAssertEqual(newer.unmetered, 3)
        XCTAssertEqual(newer.unmeteredNotice, "3 requests were not recorded, so costs are incomplete.")
    }
}
