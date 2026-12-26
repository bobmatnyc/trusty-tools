import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// The part of `PhoneRoot` that shows a session; its gate is private.
private struct GateView: View {
    let gate: PhoneGate
    let browser: OKGBrowser
    let voice: PhoneVoiceChat
    let opened: (@escaping () -> Void) -> Void

    var body: some View {
        if let store = gate.store {
            WorkspaceShell(store: store, picture: gate.picture, voiceChat: voice, systemSize: .large, offset: .constant(0), exploring: browser,
                           lock: { gate.lock() }) { files, settings in
                PhoneChat(store: store, assets: files, settings: settings, picture: gate.picture, voiceChat: voice).onAppear { opened(settings) }
            }
        } else { Text("Locked") }
    }
}

/// Why: the Explorer stands in a sheet, which outlives the lock until its dismissal ends (#14391).
/// What: the real shell, sheet and gate with an open entry; what is drawn is judged by the shades of the sheet.
/// Test: this file. The picture of the app switcher itself needs a look at a device.
@MainActor final class PhoneOKGLockTests: PictureCase {
    private func wait(_ what: String, until done: () -> Bool) async throws {
        for _ in 0..<100 where !done() { try await Task.sleep(for: .milliseconds(50)) }
        XCTAssertTrue(done(), what)
    }

    /// The shades of the middle of the sheet, without its round corners.
    private func shades(of view: UIView) throws -> Int {
        let area = view.bounds.insetBy(dx: 20, dy: 40)
        let image = UIGraphicsImageRenderer(size: area.size).image { _ in
            view.drawHierarchy(in: CGRect(origin: CGPoint(x: -area.minX, y: -area.minY), size: view.bounds.size), afterScreenUpdates: true)
        }
        return try shades(image, below: 0)
    }

    private func becomesFlat(_ view: UIView) async throws -> Bool {
        for _ in 0..<5 {
            if try shades(of: view) <= 2 { return true }
            try await Task.sleep(for: .milliseconds(20))
        }
        return false
    }

    /// The sheet with an open entry.
    private func open() async throws -> (gate: PhoneGate, browser: OKGBrowser, entry: OKGEntryState, root: UIViewController, sheet: UIView) {
        SettingsMac.reset()
        OKGMac.reset()
        let gate = PhoneGate(picture: AvatarPicture(file: .temporaryDirectory.appending(path: "none-" + UUID().uuidString)), loadPair: { nil })
        let store = SettingsMac.store()
        gate.store = store
        let browser = OKGBrowser(api: PhoneOKGTests.api(), assistant: "sample", session: store)
        var settings: (() -> Void)?
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let made = UIWindow(windowScene: scene)
        let root = UIHostingController(rootView: GateView(gate: gate, browser: browser, voice: PhoneVoiceChat()) { settings = $0 })
        made.rootViewController = root
        made.makeKeyAndVisible()
        window = made
        try await wait("the chat") { settings != nil }
        try XCTUnwrap(settings)()
        try await wait("the types in the sheet") { root.presentedViewController != nil && !browser.types.items.isEmpty }
        browser.open(try JSONDecoder().decode(OKGEntry.self, from: Data(OKGMac.river.utf8)))
        guard case .entry(let entry) = browser.steps.last else { throw ChatError("This step is no entry.") }
        try await wait("the entry") { entry.shown != nil }
        try await Task.sleep(for: .milliseconds(1200))
        let sheet = try XCTUnwrap(root.presentedViewController?.view)
        XCTAssertGreaterThan(try shades(of: sheet), 8, "the entry is drawn")
        return (gate, browser, entry, root, sheet)
    }

    func testTheLockEmptiesTheOpenExplorerBeforeItsSheetCloses() async throws {
        let (gate, browser, entry, root, sheet) = try await open()
        browser.query = "river"
        gate.lock()
        // Nothing else ran since: no view was told yet.
        XCTAssertNotNil(root.presentedViewController)
        XCTAssertTrue(browser.ended)
        XCTAssertTrue(browser.steps.isEmpty && browser.query.isEmpty)
        XCTAssertEqual([browser.types.state, browser.suggestions.state, browser.results.state], [.waiting, .waiting, .waiting])
        XCTAssertNil(entry.shown)
        XCTAssertEqual(entry.text, "")
        XCTAssertTrue(entry.links.items.isEmpty)
        let flat = try await becomesFlat(sheet)
        XCTAssertTrue(flat, "nothing is drawn")
        XCTAssertNotNil(root.presentedViewController, "the sheet still stands")
        let asked = OKGMac.requests.count
        browser.start()
        browser.open(type: "person")
        XCTAssertFalse(browser.types.asked, "an ended browser reads nothing")
        try await wait("the sheet closes") { root.presentedViewController == nil }
        XCTAssertEqual(OKGMac.requests.count, asked)
    }

    /// A change on the Mac or a new letter empties a list that is on the screen.
    func testAListMayEmptyUnderItsRows() async throws {
        let (_, browser, entry, _, sheet) = try await open()
        XCTAssertFalse(entry.links.items.isEmpty)
        OKGMac.reset { request in request.fields["cursor"] == nil ? OKGMac.page(request, []) : OKGMac.refusal(409, "changed") }
        entry.links.more()
        try await wait("the relations begin anew") { entry.links.restarted && entry.links.state == .empty }
        XCTAssertGreaterThan(try shades(of: sheet), 8, "the entry is still drawn")
        OKGMac.reset()
        browser.steps = []
        browser.query = "river"
        browser.search()
        try await wait("the results") { browser.results.state == .complete }
        try await Task.sleep(for: .milliseconds(700))
        XCTAssertGreaterThan(try shades(of: sheet), 8, "the results are drawn")
        browser.query = "rive"
        XCTAssertTrue(browser.results.items.isEmpty)
        XCTAssertGreaterThan(try shades(of: sheet), 8, "the page is still drawn")
    }

    /// The system takes the picture of the app switcher after this notice.
    func testAnInactiveAppShowsNoEntry() async throws {
        let (_, _, entry, root, sheet) = try await open()
        NotificationCenter.default.post(name: UIApplication.willResignActiveNotification, object: nil)
        let flat = try await becomesFlat(sheet)
        XCTAssertTrue(flat, "nothing is drawn")
        XCTAssertNotNil(root.presentedViewController)
        NotificationCenter.default.post(name: UIApplication.didBecomeActiveNotification, object: nil)
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertGreaterThan(try shades(of: sheet), 8, "the entry is back")
        XCTAssertNotNil(entry.shown)
    }
}
