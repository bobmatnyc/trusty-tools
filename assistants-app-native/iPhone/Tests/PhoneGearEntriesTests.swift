import XCTest

/// Why: #14212 names tests for the way to every setting, and SwiftUI gives a unit test no button to tap.
/// What: reads the sources, as `SettingsGearTests` does for the Mac. It shows that an entry exists once, not that a tap works.
/// Test: this file; `PhoneSettingsTests` opens the settings from the real chat.
final class PhoneGearEntriesTests: XCTestCase {
    private static let entries: [(what: String, code: String, file: String)] = [
        ("the gear stands directly before the avatar", """
                    .accessibilityLabel("Settings").accessibilityIdentifier("phone.settings")
                AvatarCircle(avatar: avatar, picture: picture).accessibilityIdentifier("phone.avatar")
            }
        """, "PhoneAvatar.swift"),
        ("nothing stands before the gear", """
            HStack(spacing: 0) {
                Button(action: open) { Image(systemName: "gearshape")
        """, "PhoneAvatar.swift"),
        ("the gear ends the header, after New thread, and opens the settings", """
        .accessibilityLabel("New thread").disabled((thread?.assistant ?? store.defaultAgent) == nil || store.creating)
                    PhoneGear(avatar: store.userAvatar, picture: picture.image) {
                        editing = false
                        settings()
                    }
                }
        """, "TrustyPhone.swift"),
        ("New thread creates one", "if let agent = thread?.assistant ?? store.defaultAgent { Task { await store.create(agent) } }", "TrustyPhone.swift"),
        ("the menu opens the conversations and the files", """
                    WorkspaceMenu(conversations: {
                        editing = false
                        showThreads = true
                    }, files: {
                        editing = false
                        assets()
                    })
        """, "TrustyPhone.swift"),
        ("the menu has these two entries and no setting", """
            Menu {
                Button("Conversations", systemImage: "bubble.left.and.bubble.right", action: conversations)
                Button("Threads and files", systemImage: "folder", action: files)
            } label: {
        """, "WorkspaceShell.swift"),
        ("the chat gets both ways in this order", "chat({ page = .assets }, { page = .settings })", "WorkspaceShell.swift"),
        ("the chat passes them on", "PhoneChat(store: store, assets: assets, settings: settings,", "PhoneRoot.swift"),
        ("the settings page shows the settings", """
        .sheet(isPresented: shows(.settings)) {
                        sheet(PhoneSettings(store: store,
        """, "WorkspaceShell.swift"),
        ("the files page", "sheet(assets).interactiveDismissDisabled()", "WorkspaceShell.swift"),
        ("both sheets say that the microphone is on", "MicrophoneRow(voiceChat: voiceChat)\ncontent", "WorkspaceShell.swift"),
        ("picture", "NavigationLink(value: Page.picture)", "PhoneSettings.swift"),
        ("text size", "TextSizeRow(systemSize:", "PhoneSettings.swift"),
        ("lock", "Button(\"Lock session\", systemImage: \"lock\") { close(); lock() }", "PhoneSettings.swift"),
        ("profile", "NavigationLink(\"Profile\", value: Page.profile)", "PhoneSettings.swift"),
        ("chat service", "LabeledContent(\"Chat service\"", "PhoneSettings.swift"),
        ("OKG Explorer", "Button { exploring = OKGBrowser(api: store.api, assistant: assistant, session: store) } label: {\nHStack {\nText(\"OKG Explorer\")", "PhoneSettings.swift"),
        ("the text of an entry decides about its links", "ReplyTextView(text: OKGWords.withoutBrackets(state.text), streaming: false).environment(\\.openURL, OKGLinks.action)", "OKGEntryPage.swift"),
        ("sign-ins", "NavigationLink(\"Sign-ins\", value: Page.signIns(assistant))", "PhoneSettings.swift"),
        ("Direct Bedrock", "isOn: $deviceBedrockTextOnly)", "PhoneSettings.swift"),
    ]

    /// Without comments and indents, so that only the order of the code counts.
    private func plain(_ code: String) -> String {
        code.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty && !$0.hasPrefix("//") }.joined(separator: "\n")
    }

    func testEveryEntryStandsOnceInItsPlace() throws {
        let app = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        var sources: [(name: String, code: String)] = []
        for folder in ["iPhone/Views", "Sources/TrustyDesktop"] {
            let files = try FileManager.default.contentsOfDirectory(at: app.appending(path: folder), includingPropertiesForKeys: nil)
            for file in files where file.pathExtension == "swift" {
                sources.append((file.lastPathComponent, plain(try String(contentsOf: file, encoding: .utf8))))
            }
        }
        for entry in Self.entries {
            let found = sources.flatMap { source in
                Array(repeating: source.name, count: source.code.components(separatedBy: plain(entry.code)).count - 1)
            }
            XCTAssertEqual(found, [entry.file], entry.what)
        }
    }
}
