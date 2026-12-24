import SwiftUI

enum AssistantSection: String, CaseIterable, Identifiable {
    case instructions = "Instructions", channels = "Channels", connectors = "Connectors"
    case hooks = "Hooks", skills = "Skills", memory = "Memory"
    var id: Self { self }
    static var available: [Self] {
        #if os(macOS)
        allCases
        #else
        allCases.filter { $0 != .hooks }
        #endif
    }
    var subtitle: String {
        self == .hooks ? presentation.1 : "Not available"
    }
    var presentation: (String, String) {
        switch self {
        case .instructions: ("text.alignleft", "Write instructions or ask for a suggested revision")
        case .channels: ("bubble.left.and.bubble.right", "Where this assistant can receive and send messages")
        case .connectors: ("puzzlepiece.extension", "Access to registered plugins and MCP servers")
        case .hooks: ("bolt", "Local automations on this Mac")
        case .skills: ("books.vertical", "Skills installed for this assistant")
        case .memory: ("brain", "Browse this assistant’s saved memories")
        }
    }
}

struct AssistantPane: View {
    let store: ChatStore
    let name: String
    let close: () -> Void
    let threads: () -> Void
    @State private var page: AssistantSection?

    var body: some View {
        if let page {
            LocalAssistantPage(name: name, page: page) { self.page = nil }
        } else {
            VStack(spacing: 0) {
                WorkspaceHeader(title: name, subtitle: "Assistants", close: close) {
                    Button("Threads", action: threads)
                }
                Divider()
                List(AssistantSection.available) { item in
                    Button { page = item } label: {
                        AssetRow(title: item.rawValue, subtitle: item.subtitle,
                                 icon: item.presentation.0, disclosure: true)
                    }.buttonStyle(.plain).listRowBackground(Foundry.card)
                }.assetList()
            }
        }
    }
}

/// The installed console contract covers projects and account settings only.
/// Keep navigation local until each resource has a reviewed service route.
struct LocalAssistantPage: View {
    let name: String
    let page: AssistantSection
    let close: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: page.rawValue, subtitle: name, close: close) { EmptyView() }
            Divider()
            if page == .hooks {
                ContentUnavailableView("No Local Hooks", systemImage: "bolt",
                    description: Text("There are no automations configured for " + name + " on this Mac."))
            } else {
                ContentUnavailableView("Not available", systemImage: page.presentation.0,
                    description: Text(page.rawValue + " settings for " + name + " need a Trusty service update."))
            }
        }
    }
}
