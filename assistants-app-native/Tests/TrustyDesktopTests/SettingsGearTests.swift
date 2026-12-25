import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

private final class SilentTransport: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {}
    override func stopLoading() {}
}

/// #14212: every Mac setting is behind the one gear beside the assistant's avatar.
@MainActor final class SettingsGearTests: XCTestCase {
    /// One row per way into a setting: the code that opens it and every file that may hold it.
    /// These read the sources, so they show that an entry exists once, not that a click works.
    private static let entries: [(setting: String, code: String, files: [String])] = [
        ("gear", "SettingsGear(avatar:", ["TrustyDesktop.swift"]),
        ("gear opens settings", "open: openSettings)", ["TrustyDesktop.swift"]),
        ("⌘, opens the same place", ".focusedSceneValue(\\.openTrustySettings, openSettings)", ["TrustyDesktop.swift"]),
        ("account page", "showAccount = true", ["AssetsWorkspace.swift"]),
        ("account page, without a second Lock", "WorkspaceSettings(store: store, close: { showAccount = false })", ["AssetsWorkspace.swift"]),
        ("profile", "ProfileSettings(api:", ["WorkspaceSettings.swift"]),
        ("chat service", "Button(\"Retry connection\")", ["WorkspaceSettings.swift"]),
        ("sign-ins", "AssistantSignIns(api:", ["WorkspaceSettings.swift"]),
        ("usage costs", "DesktopUsage(api:", ["WorkspaceSettings.swift"]),
        ("usage costs button", "showingUsage = true", ["WorkspaceSettings.swift"]),
        ("text size", "ConversationTextSize()", ["WorkspaceSettings.swift"]),
        ("text size, with the View menu", "@AppStorage(\"conversationTextStep\") private var step", ["SettingsGear.swift", "TrustyDesktop.swift"]),
        ("paired devices", "PairedDevicesView(api:", ["WorkspaceSettings.swift"]),
        ("paired devices button", "showingDevices = true", ["WorkspaceSettings.swift"]),
        ("lock session", "Button(action: lock)", ["AssetsWorkspace.swift"]),
        ("assistant sections", "ForEach(AssistantSection.available)", ["AssetsWorkspace.swift"]),
        ("assistant folders", "AssistantProjectEditor(api:", ["AssetsWorkspace.swift"]),
        ("assistant folders button", "configurationTarget = name", ["AssetsWorkspace.swift"]),
        ("new project", "creatingProject = true", ["AssetsWorkspace.swift"]),
        ("project", "projectDetail = item", ["AssetsWorkspace.swift"])
    ]

    func testEverySettingHasOneEntryBehindTheGear() throws {
        let folder = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appending(path: "Sources/TrustyDesktop")
        let names = try FileManager.default.contentsOfDirectory(atPath: folder.path).filter { $0.hasSuffix(".swift") }
        let sources = try names.map { name in
            let text = try String(contentsOf: folder.appending(path: name), encoding: .utf8)
            let code = text.split(separator: "\n").filter { !$0.drop(while: \.isWhitespace).hasPrefix("//") }
            return (name: name, code: code.joined(separator: "\n"))
        }
        for entry in Self.entries {
            let found = sources.flatMap { source in
                Array(repeating: source.name, count: source.code.components(separatedBy: entry.code).count - 1)
            }
            XCTAssertEqual(found.sorted(), entry.files, entry.setting)
        }
        XCTAssertEqual(AssetTab.allCases, [.assistants, .projects, .threads, .media])
        XCTAssertEqual(AssistantSection.available, [.instructions, .channels, .connectors, .hooks, .skills, .memory])
    }

    func testAvatarFollowsTheAssistantAndNamesEveryState() {
        let session = Self.session()
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        func avatar() -> AssistantAvatar {
            AssistantAvatar(name: store.activeAssistant, loaded: store.loaded, failed: store.directoryError != nil)
        }
        XCTAssertEqual(avatar(), .loading)
        store.loaded = true
        XCTAssertEqual(avatar(), .unselected)
        store.directoryError = "offline"
        XCTAssertEqual(avatar(), .failed)
        // Cached assistants stay usable while a refresh fails.
        store.assistants = ["izzie", "cto-assistant"]
        store.chooseAssistant("izzie")
        XCTAssertEqual(avatar(), .assistant("izzie"))
        XCTAssertEqual(avatar().initials, "I")
        store.chooseAssistant("cto-assistant")
        XCTAssertEqual(avatar().initials, "CA")
        XCTAssertEqual(avatar().label, "Assistant: cto-assistant")

        let states: [AssistantAvatar] = [.assistant("--"), .loading, .failed, .unselected]
        XCTAssertEqual(Set(states.map(\.label)).count, states.count)
        XCTAssertEqual(Set(states.map(\.symbol)).count, states.count)
        for state in states {
            XCTAssertEqual(state.initials, "")
            XCTAssertNotNil(NSImage(systemSymbolName: state.symbol, accessibilityDescription: nil), state.symbol)
        }
    }

    func testScopeAndTextSizeLabels() {
        XCTAssertEqual([SettingScope.allAssistants, .thisMac, .project, .assistant("izzie")].map(\.label),
                       ["All assistants", "This Mac", "One project and its assigned assistants", "Only izzie"])
        XCTAssertEqual(ConversationTextSize.title(0), "Default")
        XCTAssertNotEqual(ConversationTextSize.title(2), ConversationTextSize.title(-2))
    }

    func testGearAndAccountPageFitTheMinimumWindow() async throws {
        _ = NSApplication.shared
        let session = Self.session()
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        store.assistants = ["izzie", "cto-assistant"]
        store.chooseAssistant("izzie")
        let states: [AssistantAvatar] = [.assistant("izzie"), .assistant("cto-assistant"), .loading, .failed, .unselected]
        for state in states {
            let size = NSHostingView(rootView: SettingsGear(avatar: state, open: {})).fittingSize
            XCTAssertEqual(size, CGSize(width: 62, height: 28), state.label)
        }
        let gears = VStack { ForEach(states, id: \.label) { SettingsGear(avatar: $0, open: {}) } }.padding()
        for scheme in [ColorScheme.light, .dark] {
            let suffix = scheme == .light ? "light" : "dark"
            try await render(gears.background(Foundry.canvas).environment(\.colorScheme, scheme),
                             size: CGSize(width: 100, height: 230), name: "gear-" + suffix)
            try await render(WorkspaceSettings(store: store, close: {}).environment(\.colorScheme, scheme),
                             size: CGSize(width: 770, height: 570), name: "account-" + suffix)
        }
    }

    private static func session() -> NativeSession {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [SilentTransport.self]
        return NativeSession(port: 1, signer: .init(), challenge: "preview", process: Process(),
                             input: Pipe().fileHandleForWriting, configuration: config)
    }

    /// Writes `<name>.png` into the folder `TA_GEAR_PREVIEW` names, when it is set.
    private func render(_ view: some View, size: CGSize, name: String) async throws {
        let host = NSHostingView(rootView: view.frame(width: size.width, height: size.height))
        let window = NSWindow(contentRect: CGRect(origin: .zero, size: size),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: name.hasSuffix("dark") ? .darkAqua : .aqua)
        window.contentView = host
        window.alphaValue = 0
        window.orderBack(nil)
        defer { window.orderOut(nil); window.contentView = nil }
        try await Task.sleep(for: .milliseconds(180))
        host.layoutSubtreeIfNeeded()
        XCTAssertEqual(host.bounds.size, size)
        XCTAssertLessThanOrEqual(host.fittingSize.width, size.width)
        guard let folder = ProcessInfo.processInfo.environment["TA_GEAR_PREVIEW"] else { return }
        let image = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: image)
        try XCTUnwrap(image.representation(using: .png, properties: [:]))
            .write(to: URL(fileURLWithPath: folder).appending(path: name + ".png"))
    }
}
