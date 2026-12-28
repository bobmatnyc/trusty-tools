import SwiftUI
import XCTest
@testable import Trusty

/// Keeps the link that would open.
@MainActor private final class Jump { var url: URL? }

/// Why: the card and the settings of the shortcuts are judged from pictures (#14459).
/// What: each state of the card, and the settings page, with invented names. See `PictureCase`.
/// Test: this file fails when a picture is one flat colour. It does not judge the look.
@MainActor final class PhoneShortcutPictureTests: PictureCase {
    static let states = ["offer", "hidden", "unlisted", "elsewhere", "waiting", "overdue", "toolong", "update", "unread"]
    private var file = URL.temporaryDirectory

    override func setUp() async throws { file = .temporaryDirectory.appending(path: "shortcut-pictures-" + UUID().uuidString) }
    override func tearDown() async throws {
        try await super.tearDown()
        try? FileManager.default.removeItem(at: file)
    }

    private func card(_ state: String) async throws -> some View {
        ShortcutMac.set { s in
            s = .init()
            s.text = state == "hidden" ? "Start for \u{202E}green\u{200B} tea,\n5 minutes" : "Green tea, 5 minutes"
            if state == "elsewhere" { s.claim = ("other-device", "x") }
            if state == "unread" { (s.status, s.unread, s.values) = ("answered", true, #"{"result":"success","output":"Timer set"}"#) }
        }
        let store = await ShortcutMac.store()
        try? FileManager.default.removeItem(at: file)
        let jump = Jump()
        let runner = ShortcutRunner(file: file, grace: .zero) { jump.url = $0; return true }
        if state != "unlisted" { _ = runner.add("Tea timer") }
        if ["waiting", "overdue", "toolong", "update"].contains(state) {
            _ = await runner.start(try XCTUnwrap(store.request("r1", in: ShortcutMac.key)), of: "r1", in: ShortcutMac.key, store: store)
            let back = try XCTUnwrap(URLComponents(url: XCTUnwrap(jump.url), resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "x-success" }?.value)
            let output = state == "toolong" ? String(repeating: "Timer%20set%20", count: 420) : "Timer%20set"
            if state == "overdue" {
                runner.enteredBackground()
                await runner.awaitAnswer()
            }
            if ["toolong", "update"].contains(state) { runner.receive(try XCTUnwrap(URL(string: back + "?result=" + output))) }
            if state == "update" {
                ShortcutMac.set { $0.mode = .oldAnswer }
                await runner.deliver(in: store)
            }
        }
        let request = try XCTUnwrap(store.request("r1", in: ShortcutMac.key))
        return ScrollView {
            OwnerRequestBlock(request: request, store: store, key: ShortcutMac.key, turn: "r1").padding(18)
        }.defaultScrollAnchor(state == "toolong" ? .bottom : .top).environment(runner)
    }

    func testTheCard() async throws {
        for state in Self.states {
            for place in Self.places {
                for look in Self.looks {
                    _ = try await show(try await card(state), place, look)
                    try save("shortcut-\(state)-\(place.name)-\(look.name)")
                }
            }
        }
    }

    func testTheSettings() async throws {
        ShortcutMac.set { $0 = .init() }
        let store = await ShortcutMac.store()
        let runner = ShortcutRunner(file: file) { _ in true }
        for name in ["Tea timer", "Notiz in den Garten schreiben 🌿"] { _ = runner.add(name) }
        _ = await runner.start(try XCTUnwrap(store.request("r1", in: ShortcutMac.key)), of: "r1", in: ShortcutMac.key, store: store)
        for place in Self.places {
            for look in Self.looks {
                _ = try await show(NavigationStack { ShortcutSettings(runner: runner).modifier(SettingsSurface()) }, place, look)
                try save("shortcut-settings-\(place.name)-\(look.name)")
            }
        }
    }
}
