import Foundation
import XCTest
#if os(iOS)
@testable import Trusty
#else
@testable import TrustyDesktop
#endif

/// The queue between a chosen file and the composer (#14350); runs in the Mac and the iPhone suite.
@MainActor final class AttachmentImportsTests: XCTestCase {
    @MainActor private final class Gate {
        private var waiting: CheckedContinuation<Void, Never>?
        private var open = false
        var cancelled = false
        func wait() async {
            if !open { await withCheckedContinuation { waiting = $0 } }
            cancelled = Task.isCancelled
        }
        func release() { open = true; waiting?.resume(); waiting = nil }
    }

    private var added: [String] = []
    private var reports: [String] = []

    private func start(_ imports: AttachmentImports, _ loads: [AttachmentImports.Load]) {
        imports.start(loads, add: { self.added.append($0.name) }, report: { self.reports.append($0) })
    }

    private func item(_ name: String) -> DraftAttachment { DraftAttachment(name: name, data: Data([1])) }

    private func settle(_ done: () -> Bool) async throws {
        for _ in 0..<200 where !done() { try await Task.sleep(for: .milliseconds(10)) }
    }

    func testItemsArriveInOrderAndTheComposerWaitsForAll() async throws {
        let imports = AttachmentImports()
        let gate = Gate()
        start(imports, [{ await gate.wait(); return self.item("a") }, { self.item("b") }])
        XCTAssertTrue(imports.busy)
        XCTAssertEqual(imports.items.count, 2)
        try await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(added, [])
        gate.release()
        try await settle { !imports.busy }
        XCTAssertEqual(added, ["a", "b"])
        XCTAssertEqual(reports, [])
    }

    func testARemovedItemIsCancelledAndHoldsUpNothing() async throws {
        let imports = AttachmentImports()
        let gate = Gate()
        start(imports, [{ await gate.wait(); return self.item("a") }, { self.item("b") }])
        try await Task.sleep(for: .milliseconds(30))
        imports.remove(try XCTUnwrap(imports.items.first).id)
        try await settle { !imports.busy }
        XCTAssertEqual(added, ["b"], "the next item does not wait for the removed one")
        gate.release()
        try await settle { gate.cancelled }
        XCTAssertTrue(gate.cancelled)
        XCTAssertEqual(added, ["b"])
    }

    func testLeavingTheThreadDropsEverything() async throws {
        let imports = AttachmentImports()
        let gate = Gate()
        start(imports, [{ await gate.wait(); return self.item("a") }, { throw ChatError("late") }])
        try await Task.sleep(for: .milliseconds(30))
        imports.cancelAll()
        XCTAssertFalse(imports.busy)
        gate.release()
        try await settle { gate.cancelled }
        XCTAssertTrue(gate.cancelled)
        XCTAssertEqual(added, [])
        XCTAssertEqual(reports, [])
    }

    func testAFailedImageIsToldByItsPlaceAndTheOthersAttach() async throws {
        let imports = AttachmentImports()
        start(imports, [{ self.item("a") }, { throw AttachmentProblem(reason: .unreadable) }, { self.item("c") }])
        try await settle { !imports.busy }
        XCTAssertEqual(added, ["a", "c"])
        XCTAssertEqual(reports.count, 1)
        XCTAssertTrue(reports.first?.hasPrefix("Image 2 of 3 can’t be read") == true, reports.first ?? "")
    }

    func testSystemErrorTextIsNeverShown() async throws {
        let imports = AttachmentImports()
        let system = NSError(domain: NSCocoaErrorDomain, code: 256, userInfo: [NSLocalizedDescriptionKey: "raw system text"])
        start(imports, [{ throw system }, { throw ChatError("Our own words.") }])
        try await settle { !imports.busy }
        XCTAssertEqual(reports, ["File 1 of 2 can’t be opened. Check that it is still there, then attach it again.\nOur own words."])
    }

    func testAPromisedFileHoldsItsPlace() async throws {
        let imports = AttachmentImports()
        let places = imports.reserve(1, add: { self.added.append($0.name) }, report: { self.reports.append($0) })
        XCTAssertTrue(imports.busy)
        imports.fulfil(places[0]) { self.item("promised") }
        try await settle { !imports.busy }
        XCTAssertEqual(added, ["promised"])
    }
}
