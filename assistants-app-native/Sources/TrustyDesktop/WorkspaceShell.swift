import SwiftUI

/// Authentication constructs a fresh workspace. A launch or new session always opens chat.
struct WorkspaceShell<Chat: View>: View {
    let store: ChatStore
    let lock: () -> Void
    var editingCanvas: (Bool) -> Void = { _ in }
    @ViewBuilder let chat: (_ assets: @escaping () -> Void, _ settings: @escaping () -> Void) -> Chat
    @State private var page = Page.chat
    @State private var canvas: WorkspaceFile?
    private enum Page { case chat, assets, settings }

    var body: some View {
        Group {
            switch page {
            case .chat:
                chat({ page = .assets }, { page = .settings })
            case .assets:
                ZStack {
                    AssetsWorkspace(store: store, openChat: { key in
                        store.selection = key
                        page = .chat
                    }, openCanvas: { file in
                        canvas = file
                        editingCanvas(true)
                    }, close: { page = .chat })
                    .opacity(canvas == nil ? 1 : 0)
                    .allowsHitTesting(canvas == nil)
                    .accessibilityHidden(canvas != nil)
                    if let canvas {
                        WorkspaceCanvas(file: canvas, store: store) {
                            self.canvas = nil
                            editingCanvas(false)
                        }
                    }
                }
            case .settings:
                WorkspaceSettings(store: store, close: { page = .chat }, lock: lock)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Foundry.canvas)
        .onDisappear { editingCanvas(false) }
    }
}

struct WorkspaceMenu<Extras: View>: View {
    let assets: () -> Void
    let settings: () -> Void
    @ViewBuilder let extras: () -> Extras
    var body: some View {
        Menu {
            Button("Assets", systemImage: "square.grid.2x2", action: assets)
            Button("Settings", systemImage: "gearshape", action: settings)
            Divider()
            extras()
        } label: {
            Image(systemName: "square.grid.2x2")
            #if os(iOS)
                .frame(width: 44, height: 44)
            #endif
        }
        .accessibilityLabel("Workspace")
        .help("Assets and settings")
    }
}
