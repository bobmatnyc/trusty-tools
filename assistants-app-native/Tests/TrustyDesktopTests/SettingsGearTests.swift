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

/// Serves the profile (refused while no name is set) and a directory whose default is izzie.
/// Records each signed path. A held profile answer waits for `release`.
private final class SettingsTransport: URLProtocol, @unchecked Sendable {
    final class Server: @unchecked Sendable {
        static let profile = "/api/console/assistants/settings/profile"
        private let lock = NSLock()
        private var name: String?
        private var held: DispatchSemaphore?
        private var seen: [String] = []
        var paths: [String] { lock.withLock { seen } }
        var profileRequests: Int { paths.filter { $0 == Self.profile }.count }
        func reset(name: String?, hold: Bool = false) {
            lock.withLock { self.name = name; held = hold ? DispatchSemaphore(value: 0) : nil; seen = [] }
        }
        func release() { lock.withLock { _ = held?.signal() } }
        func answer(_ path: String) -> String? {
            let (name, held) = lock.withLock { seen.append(path); return (self.name, self.held) }
            switch path {
            case Self.profile:
                _ = held?.wait(timeout: .now() + 5)
                return name.map { #"{"name":"\#($0)","created_at":"2026-01-01"}"# }
            case "/api/assistants": return #"{"default":"izzie"}"#
            default: return nil
            }
        }
    }
    static let server = Server()

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        guard let url = request.url, request.value(forHTTPHeaderField: "X-TA-Signature") != nil,
              let body = Self.server.answer(url.path),
              let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: nil) else {
            client?.urlProtocol(self, didFailWithError: URLError(.badServerResponse))
            return
        }
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
}

/// #14212, #14907: every Mac setting is behind the avatar menu, rightmost in the toolbar.
@MainActor final class SettingsGearTests: XCTestCase {
    /// One row per way into a setting: the code that opens it and every file that may hold it.
    /// These read the sources, so they show that an entry exists once, not that a click works.
    private static let entries: [(setting: String, code: String, files: [String])] = [
        // #14907: the avatar, rightmost, holds Settings; no gear is left.
        ("avatar menu", "AccountMenu(avatar:", ["TrustyDesktop.swift"]),
        ("avatar at the upper right", "ToolbarItem(placement: .primaryAction) {\n                AccountMenu(avatar:", ["TrustyDesktop.swift"]),
        ("no gear", "gearshape", []),
        ("New thread, its own button", "Label(\"New thread\", systemImage: \"square.and.pencil\")", ["TrustyDesktop.swift"]),
        ("New thread creates one", "Task { await store.create(id) }", ["TrustyDesktop.swift"]),
        ("the avatar menu's one Settings item", "Button(\"Settings…\", action: open)", ["SettingsGear.swift"]),
        ("avatar loads the name", "store.loadUserName()", ["TrustyDesktop.swift"]),
        ("selected assistant in the toolbar", "Text(store.activeAssistant.map(AssistantName.display) ?? \"Choose assistant\")", ["TrustyDesktop.swift"]),
        ("avatar menu opens settings", "open: openSettings)", ["TrustyDesktop.swift"]),
        ("⌘, from every page, not only the chat", ".focusedSceneValue(\\.openTrustySettings", ["WorkspaceShell.swift"]),
        ("ids stay the directory's accessibility ids", "\"settings.directory.\" + name", ["AssistantDirectory.swift"]),
        ("⌘, key", ".keyboardShortcut(\",\", modifiers: .command)", ["TrustyDesktop.swift"]),
        ("⌘, menu command", "DesktopSettingsCommands()", ["TrustyDesktop.swift"]),
        ("the chat gets the workspace page", "{ openSettings, _ in", ["NativeSession.swift"]),
        ("the chat passes that page on", "DesktopView(store: store, openSettings: openSettings", ["NativeSession.swift"]),
        ("the workspace page comes first", "chat({ page = .assets }, { page = .settings })", ["WorkspaceShell.swift"]),
        ("sidebar with every tab", "ForEach(AssetTab.allCases) { section in", ["AssetsWorkspace.swift"]),
        ("account page", "showAccount = true", ["AssetsWorkspace.swift"]),
        ("account page, without a second Lock", "WorkspaceSettings(store: store, close: { showAccount = false })", ["AssetsWorkspace.swift"]),
        ("profile", "ProfileSettings(api:", ["WorkspaceSettings.swift"]),
        ("chat service", "Button(\"Retry connection\")", ["WorkspaceSettings.swift"]),
        ("sign-ins", "AssistantSignIns(api:", ["WorkspaceSettings.swift"]),
        ("usage costs", "DesktopUsage(api:", ["WorkspaceSettings.swift"]),
        ("usage costs button", "showingUsage = true", ["WorkspaceSettings.swift"]),
        ("contacts", "ContactsSheet(sync:", ["WorkspaceSettings.swift"]),
        ("contacts button", "showingContacts = true", ["WorkspaceSettings.swift"]),
        ("text size", "ConversationTextSize()", ["WorkspaceSettings.swift"]),
        ("text size, with the View menu", "@AppStorage(\"conversationTextStep\") private var step", ["SettingsGear.swift", "TrustyDesktop.swift"]),
        ("speech recognition", "DictationSettings()", ["WorkspaceSettings.swift"]),
        ("paired devices", "PairedDevicesView(api:", ["WorkspaceSettings.swift"]),
        ("paired devices button", "showingDevices = true", ["WorkspaceSettings.swift"]),
        ("lock session", "Button(action: lock)", ["AssetsWorkspace.swift"]),
        ("assistant sections", "ForEach(AssistantSection.available)", ["AssetsWorkspace.swift"]),
        ("assistant folders", "AssistantProjectEditor(api:", ["AssetsWorkspace.swift"]),
        ("assistant folders button", "configurationTarget = name", ["AssetsWorkspace.swift"]),
        ("new project", "creatingProject = true", ["AssetsWorkspace.swift"]),
        ("project", "projectDetail = item", ["AssetsWorkspace.swift"])
    ]

    func testEverySettingHasOneEntryBehindTheAvatar() throws {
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

    /// #14907: names show capitalized; the id is what the store keeps and selects.
    func testAssistantNamesShowCapitalizedAndIDsStay() {
        for (id, shown) in [("izzie", "Izzie"), ("assistant", "Assistant"), ("cto-assistant", "Cto Assistant"),
                            ("max_2", "Max 2"), ("Izzie", "Izzie"), ("-", "-"), ("", "")] {
            XCTAssertEqual(AssistantName.display(id), shown, id)
        }
        let session = Self.session()
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        store.assistants = ["izzie", "cto-assistant"]
        store.chooseAssistant("cto-assistant")
        XCTAssertEqual(store.activeAssistant, "cto-assistant")
        store.chooseAssistant(AssistantName.display("izzie"))
        XCTAssertEqual(store.activeAssistant, "cto-assistant", "a display name is never an id")
        XCTAssertEqual(store.assistants, ["izzie", "cto-assistant"])
    }

    /// #14907: every shown or spoken assistant name goes through `AssistantName.display`, as the
    /// toolbar's does. Reads the sources: a line with a display call (`Text`, `Label`, `Section`,
    /// `Button`, `LabeledContent`, `.help`, `.accessibilityLabel`, `title:`, `placeholder:`, `value:`)
    /// must not carry `assistant` or `agent` raw, and the listed raw forms appear nowhere.
    func testNoShownAssistantNameIsRaw() throws {
        let folder = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appending(path: "Sources/TrustyDesktop")
        func regex(_ pattern: String) throws -> NSRegularExpression { try NSRegularExpression(pattern: pattern) }
        let display = try regex(#"\bText\(|\bLabel\(|\bSection\(|\bLabeledContent\(|\bButton\(|\.help\(|\.accessibilityLabel\(|\b(title|subtitle|placeholder|value):"#)
        let raw = try [
            #"\\\(\s*(\w+\.)*(assistant|agent)\s*\)"#,
            #"\+\s*\b(\w+\.)*(assistant|agent)\s*[)+]"#,
            #"(\bText|\bLabel|\bSection|\bButton|\bLabeledContent)\(\s*\b(\w+\.)*(assistant|agent)\s*[,)+]"#,
            #"\b(title|subtitle|placeholder|value):\s*\b(\w+\.)*(assistant|agent)\s*[,)]"#
        ].map(regex)
        let banned = ["assistants.sorted().joined(", "AssetRow(title: name,", "Label(name, systemImage",
                      #""Remove \(name)"#, #""Give \(name)"#]
        func matches(_ expression: NSRegularExpression, _ line: String) -> Bool {
            expression.firstMatch(in: line, range: NSRange(line.startIndex..., in: line)) != nil
        }
        var hits: [String] = []
        let names = try FileManager.default.contentsOfDirectory(atPath: folder.path).filter { $0.hasSuffix(".swift") }
        for name in names {
            let text = try String(contentsOf: folder.appending(path: name), encoding: .utf8)
            for (index, line) in text.components(separatedBy: "\n").enumerated()
            where !line.drop(while: \.isWhitespace).hasPrefix("//") {
                let code = line.components(separatedBy: " // ")[0]
                let raws = matches(display, code) && raw.contains { matches($0, code) }
                let rawPicker = code.contains("assistants") && code.contains("{ Text($0).tag($0) }")
                if raws || rawPicker || banned.contains(where: { code.contains($0) }) { hits.append("\(name):\(index + 1)") }
            }
        }
        XCTAssertEqual(hits, [], "a raw assistant id is shown")
        XCTAssertTrue(matches(raw[0], #"Text("Tell \(key.assistant)")"#), "the scan can fail")
        XCTAssertEqual(ChatAPI.settingsIssue(["cto-assistant", "sign-ins"], status: 400, data: Data("reserved service key".utf8)),
                       "Trusty needs a service update to check linked accounts for Cto Assistant.")
    }

    /// #14907: ⌘, opens Settings from chat and leaves every other page where it is.
    func testCommandCommaOpensSettingsOnlyFromChat() {
        typealias Shell = WorkspaceShell<EmptyView>
        XCTAssertEqual(Shell.settingsPage(from: .chat), .assets)
        XCTAssertEqual(Shell.settingsPage(from: .assets), .assets)
        XCTAssertEqual(Shell.settingsPage(from: .settings), .settings)
        XCTAssertEqual(UserAvatar(name: "River Stone").menuLabel, "Account menu, signed in as River Stone")
        XCTAssertEqual(UserAvatar(name: nil).menuLabel, "Account menu")
    }

    func testUserInitialsAndLabels() {
        for (name, initials, label) in [("River M. Stone", "RS", "Signed in as River M. Stone"),
                                        (" lee ", "L", "Signed in as lee"), ("  ", "", "Account")] {
            XCTAssertEqual(UserAvatar(name: name).initials, initials)
            XCTAssertEqual(UserAvatar(name: name).label, label)
        }
        XCTAssertEqual(UserAvatar(name: nil), UserAvatar(name: ""))
    }

    func testUserNameLoadsOnceAndIgnoresTheAssistant() async {
        let session = Self.session(SettingsTransport.self)
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        store.assistants = ["izzie", "cto-assistant"]
        store.chooseAssistant("izzie")
        SettingsTransport.server.reset(name: nil)
        await store.loadUserName()
        XCTAssertEqual(store.userAvatar.label, "Account", "a refused profile")
        SettingsTransport.server.reset(name: "River Stone")
        store.directoryError = "offline"
        await store.loadUserName()
        XCTAssertEqual(SettingsTransport.server.profileRequests, 0, "offline")
        store.directoryError = nil
        await store.loadUserName()
        XCTAssertEqual(store.userAvatar.initials, "RS")
        store.chooseAssistant("cto-assistant")
        await store.loadUserName()
        XCTAssertEqual(store.userAvatar.initials, "RS")
        XCTAssertEqual(SettingsTransport.server.profileRequests, 1)
        store.directoryError = "offline"
        XCTAssertEqual(store.userAvatar.label, "Account")
        store.directoryError = nil
        store.userName = "Ada Lark" // what the account page reports after a save
        XCTAssertEqual(store.userAvatar.initials, "AL")
    }

    func testNameArrivingAfterALockNeverReachesTheNextSession() async throws {
        let session = Self.session(SettingsTransport.self)
        defer { session.close() }
        SettingsTransport.server.reset(name: "River Stone", hold: true)
        let old = ChatStore(api: .init(session: session))
        let gate = SessionGate(cache: { _, _ in preconditionFailure("no owner here") })
        gate.store = old
        let load = Task { await old.loadUserName() }
        try await Self.wait { SettingsTransport.server.profileRequests == 1 }
        // The gate has no session of its own here, so the transport stays open: the worst case.
        gate.lock()
        XCTAssertNil(gate.store)
        gate.store = ChatStore(api: .init(session: session))
        SettingsTransport.server.release()
        await load.value
        XCTAssertEqual(old.userName, "River Stone", "the answer did arrive after the lock")
        XCTAssertEqual(gate.store?.userAvatar.label, "Account")

        // Closing the session, as a lock does, ends an unanswered load without a name.
        let closing = Self.session()
        let store = ChatStore(api: .init(session: closing))
        let pending = Task { await store.loadUserName() }
        try await Task.sleep(for: .milliseconds(50))
        closing.close()
        await pending.value
        XCTAssertNil(store.userName)
    }

    func testTheChatOpensTheWorkspaceNotTheAccountPage() async throws {
        _ = NSApplication.shared
        let session = Self.session(SettingsTransport.self)
        defer { session.close() }
        SettingsTransport.server.reset(name: "River Stone")
        let store = ChatStore(api: .init(session: session))
        // The first closure is the one the gear and ⌘, receive.
        let shell = WorkspaceShell(store: store, lock: {}) { openSettings, _ in
            Color.clear.onAppear(perform: openSettings)
        }
        try await render(shell, size: CGSize(width: 770, height: 570), name: "workspace") {
            try await Self.wait { SettingsTransport.server.paths.contains("/api/threads") }
        }
        XCTAssertTrue(SettingsTransport.server.paths.contains("/api/threads"), "the workspace loads the directory")
        XCTAssertEqual(SettingsTransport.server.profileRequests, 0, "the account page loads the profile")
    }

    func testSignInsFollowAnActiveAssistantWithoutAThread() async throws {
        _ = NSApplication.shared
        let session = Self.session(SettingsTransport.self)
        defer { session.close() }
        SettingsTransport.server.reset(name: "River Stone")
        let store = ChatStore(api: .init(session: session))
        store.assistants = ["izzie", "cto-assistant"]
        store.chooseAssistant("cto-assistant")
        XCTAssertNil(store.selection)
        func signIns() -> [String] { SettingsTransport.server.paths.filter { $0.hasSuffix("/sign-ins") } }
        // Tall enough to show every section, so Sign-ins loads.
        try await render(WorkspaceSettings(store: store, close: {}), size: CGSize(width: 770, height: 1400),
                         name: "account-sign-ins") {
            try await Self.wait { SettingsTransport.server.paths.contains("/api/assistants") && !signIns().isEmpty }
        }
        XCTAssertEqual(Set(signIns()), ["/api/console/assistants/cto-assistant/sign-ins"])
    }

    func testAccountPageGivesTheProfileNameToTheAvatar() async throws {
        _ = NSApplication.shared
        let session = Self.session(SettingsTransport.self)
        defer { session.close() }
        SettingsTransport.server.reset(name: "River Stone")
        let store = ChatStore(api: .init(session: session))
        store.userName = "Old Name"
        try await render(WorkspaceSettings(store: store, close: {}), size: CGSize(width: 770, height: 570),
                         name: "account-profile") {
            try await Self.wait { store.userName != "Old Name" }
        }
        XCTAssertEqual(store.userAvatar.initials, "RS")
    }

    func testScopeAndTextSizeLabels() {
        XCTAssertEqual([SettingScope.allAssistants, .thisMac, .project, .assistant("izzie")].map(\.label),
                       ["All assistants", "This Mac", "One project and its assigned assistants", "Only Izzie"])
        XCTAssertEqual(ConversationTextSize.title(0), "Default")
        XCTAssertNotEqual(ConversationTextSize.title(2), ConversationTextSize.title(-2))
    }

    func testAvatarAndAccountPageFitTheMinimumWindow() async throws {
        _ = NSApplication.shared
        let session = Self.session()
        defer { session.close() }
        let store = ChatStore(api: .init(session: session))
        store.assistants = ["izzie", "cto-assistant"]
        store.chooseAssistant("izzie")
        let states = [UserAvatar(name: "River Stone"), UserAvatar(name: "lee"), UserAvatar(name: nil)]
        for state in states {
            let size = NSHostingView(rootView: AccountMenu(avatar: state, open: {})).fittingSize
            XCTAssertEqual(size, CGSize(width: 26, height: 26), state.label)
        }
        let gears = VStack { ForEach(states, id: \.label) { AccountMenu(avatar: $0, open: {}) } }.padding()
        for scheme in [ColorScheme.light, .dark] {
            let suffix = scheme == .light ? "light" : "dark"
            try await render(gears.background(Foundry.canvas).environment(\.colorScheme, scheme),
                             size: CGSize(width: 100, height: 140), name: "gear-" + suffix)
            try await render(WorkspaceSettings(store: store, close: {}).environment(\.colorScheme, scheme),
                             size: CGSize(width: 770, height: 570), name: "account-" + suffix)
        }
    }

    private static func session(_ transport: URLProtocol.Type = SilentTransport.self) -> NativeSession {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [transport]
        return NativeSession(port: 1, signer: .init(), challenge: "preview", process: Process(),
                             input: Pipe().fileHandleForWriting, configuration: config)
    }

    /// Returns after two seconds at most; the caller asserts the outcome.
    private static func wait(until done: () -> Bool) async throws {
        for _ in 0..<100 where !done() { try await Task.sleep(for: .milliseconds(20)) }
    }

    /// Writes `<name>.png` into the folder `TA_GEAR_PREVIEW` names, when it is set.
    private func render(_ view: some View, size: CGSize, name: String,
                        until ready: () async throws -> Void = {}) async throws {
        let host = NSHostingView(rootView: view.frame(width: size.width, height: size.height))
        let window = NSWindow(contentRect: CGRect(origin: .zero, size: size),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: name.hasSuffix("dark") ? .darkAqua : .aqua)
        window.contentView = host
        window.alphaValue = 0
        window.orderBack(nil)
        defer { window.orderOut(nil); window.contentView = nil }
        try await Task.sleep(for: .milliseconds(180))
        try await ready()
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
