import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

/// Never answers: the pages under test need no service reply.
private final class QuietTransport: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {}
    override func stopLoading() {}
}

/// Takes key status off screen, so it receives keys as the app's window does.
private final class TestWindow: NSWindow {
    override var canBecomeKey: Bool { true }
}

/// Settings > Assistant > Channels had no way out (see #14909). Each test drives the page with
/// the events a person sends: a click near the Back chevron, and Escape.
@MainActor final class SettingsTrapTests: XCTestCase {
    private final class Count { var value = 0 }
    private final class Placed { var frame = CGRect.null }
    private let size = CGSize(width: 770, height: 570)

    private static func session() -> NativeSession {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [QuietTransport.self]
        return NativeSession(port: 1, signer: .init(), challenge: "test", process: Process(),
                             input: Pipe().fileHandleForWriting, configuration: config)
    }

    /// Opaque and off screen, ordered back as the passing click tests do (ModelDictationTests); a
    /// window with alpha 0 took no click. It is still made key, for Escape.
    private func show(_ view: some View) async throws -> TestWindow {
        _ = NSApplication.shared
        let host = NSHostingView(rootView: view.frame(width: size.width, height: size.height))
        let window = TestWindow(contentRect: CGRect(origin: CGPoint(x: -12000, y: -12000), size: size),
                                styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        window.orderBack(nil)
        window.makeKey()
        try await settle()
        host.layoutSubtreeIfNeeded()
        return window
    }

    private func settle() async throws {
        for _ in 0..<10 { try await Task.sleep(for: .milliseconds(20)) }
    }

    private func close(_ window: NSWindow) {
        window.orderOut(nil)
        window.contentView = nil
    }

    /// A click at a point given from the window's top left.
    private func click(_ window: NSWindow, x: CGFloat, fromTop y: CGFloat) async throws {
        let point = CGPoint(x: x, y: size.height - y)
        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            let event = try XCTUnwrap(NSEvent.mouseEvent(
                with: type, location: point, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: 1, pressure: 1))
            window.sendEvent(event)
        }
        try await settle()
    }

    private func pressEscape(_ window: NSWindow) async throws {
        let escape = String(Character(UnicodeScalar(UInt8(27))))
        let event = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: window.windowNumber, context: nil, characters: escape,
            charactersIgnoringModifiers: escape, isARepeat: false, keyCode: 53))
        if !window.performKeyEquivalent(with: event) { window.sendEvent(event) }
        try await settle()
    }

    /// The header's Back button is 32 by 36 points from x = 14, y = 8. The chevron glyph sits at
    /// its centre, about 8 points wide; x = 18 is inside the frame and clear of the glyph.
    func testChannelsPageBackTakesItsWholeFrame() async throws {
        // The harness delivers a click: a plain button where Back sits counts one.
        let probed = Count()
        let probe = try await show(Button { probed.value += 1 } label: {
            Rectangle().fill(Color.gray).frame(width: 32, height: 36)
        }
            .buttonStyle(.plain).padding(.leading, 14).padding(.top, 8)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading))
        try await click(probe, x: 18, fromTop: 26)
        close(probe)
        XCTAssertEqual(probed.value, 1, "the harness delivered no click to a plain button")

        let session = Self.session()
        defer { session.close() }
        let closed = Count()
        let placed = Placed()
        let page = LocalAssistantPage(api: ChatAPI(session: session), name: "assistant", page: .channels) {
            closed.value += 1
        }
        let window = try await show(page.onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: {
            placed.frame = $0
        })
        defer { close(window) }
        // The clicks aim at the header: the page starts at the window's top, and the header is
        // 36 points of Back between 8-point margins.
        XCTAssertEqual(placed.frame, CGRect(origin: .zero, size: size), "the page does not fill the window from its top")
        let header = NSHostingView(rootView: WorkspaceHeader(title: AssistantSection.channels.rawValue,
                                                             subtitle: AssistantName.display("assistant"),
                                                             close: {}) { EmptyView() }).fittingSize
        XCTAssertEqual(header.height, 52, "the header's Back frame is not at y = 8 to 44")
        try await click(window, x: 30, fromTop: 26)
        XCTAssertEqual(closed.value, 1, "a click on the chevron itself goes back")
        try await click(window, x: 18, fromTop: 26)
        XCTAssertEqual(closed.value, 2, "a click inside the Back frame, beside the chevron, did nothing")
    }

    func testEscapeLeavesTheChannelsPage() async throws {
        let session = Self.session()
        defer { session.close() }
        let closed = Count()
        let window = try await show(LocalAssistantPage(api: ChatAPI(session: session), name: "assistant",
                                                       page: .channels) { closed.value += 1 })
        defer { close(window) }
        try await pressEscape(window)
        XCTAssertEqual(closed.value, 1, "Escape on Channels did nothing")
    }

    /// The Settings home, where the generic assistant is chosen, returns to chat on Escape.
    func testEscapeOnSettingsHomeReturnsToChat() async throws {
        let session = Self.session()
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        store.assistants = ["assistant", "izzie"]
        store.chooseAssistant("assistant")
        let left = Count()
        let window = try await show(AssetsWorkspace(store: store, lock: {}, openChat: { _ in }, openCanvas: { _ in },
                                                    close: { left.value += 1 }))
        defer { close(window) }
        try await pressEscape(window)
        XCTAssertEqual(left.value, 1, "Escape on the Settings home did nothing")
    }
}
