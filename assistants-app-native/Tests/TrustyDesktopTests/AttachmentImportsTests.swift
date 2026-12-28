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

    private func queue() -> AttachmentImports { AttachmentImports { self.added.append($0.name); return nil } }

    private func item(_ name: String) -> DraftAttachment { DraftAttachment(name: name, data: Data([1])) }

    private func settle(_ done: () -> Bool) async throws {
        for _ in 0..<200 where !done() { try await Task.sleep(for: .milliseconds(10)) }
    }

    func testItemsArriveInOrderAndTheComposerWaitsForAll() async throws {
        let imports = queue()
        let gate = Gate()
        imports.start([{ await gate.wait(); return self.item("a") }, { self.item("b") }])
        XCTAssertTrue(imports.busy)
        XCTAssertEqual(imports.items.count, 2)
        try await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(added, [])
        gate.release()
        try await settle { !imports.busy }
        XCTAssertEqual(added, ["a", "b"])
        XCTAssertNil(imports.notice)
    }

    func testARemovedItemIsCancelledAndHoldsUpNothing() async throws {
        let imports = queue()
        let gate = Gate()
        imports.start([{ await gate.wait(); return self.item("a") }, { self.item("b") }])
        try await Task.sleep(for: .milliseconds(30))
        imports.remove(try XCTUnwrap(imports.items.first).id)
        try await settle { !imports.busy }
        XCTAssertEqual(added, ["b"], "the next item does not wait for the removed one")
        gate.release()
        try await settle { gate.cancelled }
        XCTAssertTrue(gate.cancelled)
        XCTAssertEqual(added, ["b"])
    }

    func testDeletingTheThreadDropsEverything() async throws {
        let imports = queue()
        let gate = Gate()
        imports.start([{ await gate.wait(); return self.item("a") }, { throw ChatError("late") }])
        try await Task.sleep(for: .milliseconds(30))
        imports.cancelAll()
        XCTAssertFalse(imports.busy)
        gate.release()
        try await settle { gate.cancelled }
        XCTAssertTrue(gate.cancelled)
        XCTAssertEqual(added, [])
        XCTAssertNil(imports.notice)
    }

    func testAFailedImageIsToldByItsPlaceAndTheOthersAttach() async throws {
        let imports = queue()
        imports.start([{ self.item("a") }, { throw AttachmentProblem(reason: .unreadable) }, { self.item("c") }])
        try await settle { !imports.busy }
        XCTAssertEqual(added, ["a", "c"])
        XCTAssertTrue(imports.notice?.hasPrefix("Image 2 of 3 can’t be read") == true, imports.notice ?? "")
    }

    func testSystemErrorTextIsNeverShown() async throws {
        let imports = queue()
        let system = NSError(domain: NSCocoaErrorDomain, code: 256, userInfo: [NSLocalizedDescriptionKey: "raw system text"])
        imports.start([{ throw system }, { throw ChatError("Our own words.") }])
        try await settle { !imports.busy }
        XCTAssertEqual(imports.notice, "File 1 of 2 can’t be opened. Check that it is still there, then attach it again.\nOur own words.")
    }

    func testAPromisedFileHoldsItsPlace() async throws {
        let imports = queue()
        let places = imports.reserve(1)
        XCTAssertTrue(imports.busy)
        imports.fulfil(places[0]) { self.item("promised") }
        try await settle { !imports.busy }
        XCTAssertEqual(added, ["promised"])
    }

    private let one = ThreadKey(assistant: "sample", thread: "one")
    private let two = ThreadKey(assistant: "sample", thread: "two")

    private func store(_ box: DraftBox) -> ChatStore {
        #if os(iOS)
        let session = NativeSession(key: .simulator(.init()), base: URL(string: "http://127.0.0.1:1/api")!, challenge: "fixture")
        #else
        let session = NativeSession(port: 1, signer: .init(), challenge: "fixture", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: .ephemeral)
        #endif
        return ChatStore(api: ChatAPI(session: session), draftBox: box)
    }

    /// A lock drops the store; the item and a failure's message are there after the unlock.
    func testAnItemInWorkOutlivesItsStore() async throws {
        let box = DraftBox()
        let gate = Gate()
        var first: ChatStore? = store(box)
        first?.draftBox.imports(one).start([{ await gate.wait(); return self.item("photo.jpg") }, { throw AttachmentProblem(reason: .unreadable) }])
        try await Task.sleep(for: .milliseconds(30))
        weak var old = first
        first?.close()
        first = nil
        XCTAssertNil(old, "nothing in work holds the closed store")
        gate.release()
        try await settle { !box.importing }
        let next = store(box)
        XCTAssertFalse(gate.cancelled)
        XCTAssertEqual(next.attachments[one]?.map(\.name), ["photo.jpg"])
        XCTAssertTrue(next.draftBox.imports(one).notice?.hasPrefix("Image 2 of 2") == true)
    }

    func testAnItemLandsInItsOwnThreadAfterAThreadChange() async throws {
        let store = store(DraftBox())
        let gate = Gate()
        store.selection = one
        store.draftBox.imports(one).start([{ await gate.wait(); return self.item("photo.jpg") }])
        try await Task.sleep(for: .milliseconds(30))
        store.selection = two
        XCTAssertFalse(store.draftBox.imports(two).busy, "Send in the other thread is not held up")
        gate.release()
        try await settle { !store.draftBox.importing }
        XCTAssertEqual(store.attachments[one]?.map(\.name), ["photo.jpg"])
        XCTAssertNil(store.attachments[two])
    }

    func testDiscardingAThreadCancelsItsItems() async throws {
        let box = DraftBox()
        let gate = Gate()
        box.imports(one).start([{ await gate.wait(); return self.item("photo.jpg") }])
        try await Task.sleep(for: .milliseconds(30))
        box.discard(one)
        gate.release()
        try await settle { gate.cancelled }
        XCTAssertTrue(gate.cancelled)
        XCTAssertNil(box.attachments[one])
    }

    func testAFileOverTheCountIsTold() async throws {
        let box = DraftBox()
        box.attachments[one] = (0..<5).map { item("\($0)") }
        box.imports(one).start([{ self.item("sixth") }])
        try await settle { !box.importing }
        XCTAssertEqual(box.attachments[one]?.count, 5)
        XCTAssertNotNil(box.imports(one).notice)
    }
}
