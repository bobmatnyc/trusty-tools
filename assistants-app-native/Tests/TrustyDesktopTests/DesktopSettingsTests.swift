import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

private final class SettingsPreviewTransport: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {}
    override func stopLoading() {}
}

@MainActor final class DesktopSettingsTests: XCTestCase {
    func testSettingsHomeAtMinimumWindowSize() async throws {
        _ = NSApplication.shared
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [SettingsPreviewTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "preview", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: config)
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        store.assistants = ["izzie", "cto-assistant"]
        store.chooseAssistant("izzie")
        let page = AssetsWorkspace(store: store, lock: {}, openChat: { _ in }, openCanvas: { _ in }, close: {})
        let host = NSHostingView(rootView: page.frame(width: 770, height: 570).environment(\.colorScheme, .light))
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 770, height: 570),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        window.alphaValue = 0
        window.orderBack(nil)
        defer { window.orderOut(nil); window.contentView = nil }
        try await Task.sleep(for: .milliseconds(180))
        host.layoutSubtreeIfNeeded()
        XCTAssertEqual(host.bounds.size, CGSize(width: 770, height: 570))
        XCTAssertEqual(Set(AssetTab.allCases.map(\.symbol)).count, 4)
        XCTAssertEqual(AssetTab.allCases.map(\.rawValue), ["Assistants", "Projects", "Threads", "Media"])
        XCTAssertEqual(AssistantSection.available.map(\.rawValue),
                       ["Instructions", "Channels", "Connectors", "Hooks", "Skills", "Memory"])
        XCTAssertEqual(AssistantSection.available.filter { $0.subtitle == "Not available" },
                       [.instructions, .channels, .connectors, .skills, .memory])
        if let path = ProcessInfo.processInfo.environment["TA_SETTINGS_PREVIEW"] {
            let image = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
            host.cacheDisplay(in: host.bounds, to: image)
            try XCTUnwrap(image.representation(using: .png, properties: [:])).write(to: URL(fileURLWithPath: path))
        }
    }
}
