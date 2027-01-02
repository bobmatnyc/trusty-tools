import SwiftUI

/// Authentication constructs a fresh workspace. A launch or new session always opens chat.
struct WorkspaceShell<Chat: View>: View {
    let store: ChatStore
    #if os(iOS)
    let picture: AvatarPicture
    let voiceChat: PhoneVoiceChat
    let systemSize: DynamicTypeSize
    @Binding var offset: Int
    /// The settings begin in the Explorer; only for tests.
    var exploring: OKGBrowser?
    #endif
    let lock: () -> Void
    var editingCanvas: (Bool) -> Void = { _ in }
    @ViewBuilder let chat: (_ assets: @escaping () -> Void, _ settings: @escaping () -> Void) -> Chat
    @State private var page = Page.chat
    @State private var canvas: WorkspaceFile?
    enum Page { case chat, assets, settings }

    #if os(iOS)
    @Environment(\.dynamicTypeSize) private var textSize

    private func shows(_ wanted: Page) -> Binding<Bool> {
        Binding { page == wanted } set: { if !$0, page == wanted { page = .chat } }
    }

    private func sheet(_ content: some View) -> some View {
        VStack(spacing: 0) {
            MicrophoneRow(voiceChat: voiceChat)
            content
        }
        .background(Foundry.canvas).foregroundStyle(Foundry.text).tint(Foundry.accent)
        .dynamicTypeSize(textSize).presentationSizing(.page)
    }
    #endif

    var body: some View {
        Group {
            #if os(macOS)
            switch page {
            case .chat: conversation
            case .assets: assets
            case .settings: WorkspaceSettings(store: store, close: { page = .chat }, lock: lock)
            }
            #else
            // #14212: sheets over the chat, which stays as it is: its place, its draft, a running reply or dictation.
            conversation
                .sheet(isPresented: shows(.settings)) {
                    sheet(PhoneSettings(store: store, assistant: store.selection?.assistant ?? store.defaultAgent, picture: picture,
                                        systemSize: systemSize, offset: $offset, exploring: exploring, lock: lock) { page = .chat })
                }
                .sheet(isPresented: shows(.assets)) {
                    // No swipe down: an edited file could be open.
                    sheet(assets).interactiveDismissDisabled()
                }
            #endif
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Foundry.canvas)
        .onDisappear { editingCanvas(false) }
        #if os(macOS)
        // #14907: published here, not by the chat, so ⌘, works on every page.
        .focusedSceneValue(\.openTrustySettings, { page = Self.settingsPage(from: page) })
        #endif
    }

    #if os(macOS)
    /// Why: #14907 ⌘, opens Settings from chat and must do nothing inside Settings, where
    /// leaving would skip a pane's unsaved-edit guard.
    /// What: chat goes to the Settings workspace; every other page stays where it is.
    /// Test: `SettingsGearTests.testCommandCommaOpensSettingsOnlyFromChat`.
    static func settingsPage(from page: Page) -> Page { page == .chat ? .assets : page }
    #endif

    private var conversation: some View { chat({ page = .assets }, { page = .settings }) }

    private var assets: some View {
        ZStack {
            AssetsWorkspace(store: store, lock: lock, openChat: { key in
                store.selection = key
                page = .chat
            }, openCanvas: { file in
                canvas = file
                editingCanvas(true)
            }, close: { page = .chat })
            .opacity(canvas == nil ? 1 : 0)
            .disabled(canvas != nil) // #14909: the canvas's Back alone holds Escape
            .allowsHitTesting(canvas == nil)
            .accessibilityHidden(canvas != nil)
            if let canvas {
                WorkspaceCanvas(file: canvas, store: store) {
                    self.canvas = nil
                    editingCanvas(false)
                }
            }
        }
    }
}

#if os(iOS)
/// Browsers only; every setting is under the gear (#14212).
struct WorkspaceMenu: View {
    let conversations: () -> Void
    let files: () -> Void
    var body: some View {
        Menu {
            Button("Conversations", systemImage: "bubble.left.and.bubble.right", action: conversations)
            Button("Threads and files", systemImage: "folder", action: files)
        } label: {
            Image(systemName: "square.grid.2x2")
                .frame(width: 44, height: 44)
        }
        .accessibilityLabel("Workspace")
    }
}

#endif

extension View {
    func workspaceDecision<Actions: View>(_ title: String, active: Bool,
                                          @ViewBuilder actions: () -> Actions) -> some View {
        disabled(active).safeAreaInset(edge: .top, spacing: 0) {
            if active {
                VStack(alignment: .leading, spacing: 8) {
                    Text(title).font(.headline)
                    ViewThatFits(in: .horizontal) {
                        HStack { actions() }.fixedSize(horizontal: true, vertical: false)
                        VStack(alignment: .leading) { actions() }
                    }.buttonStyle(.bordered)
                }
                .padding().frame(maxWidth: .infinity, alignment: .leading).background(Foundry.card)
            }
        }
    }
}
