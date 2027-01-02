import SwiftUI

/// Where a section's data comes from (#14672).
enum SectionSource: Equatable { case service, notServed, notRead }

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
    /// Why: #14672 a section must say what it read; "Not available" hid why, and Hooks claimed
    /// an empty list it never checked.
    /// What: Memory reads the console through the Mac gateway; Hooks are not read by this app;
    /// every other section has no service route yet. None of these is an error.
    /// Test: `AssistantSettingsTests.testSectionsSayWhyTheyAreUnavailable`.
    var source: SectionSource {
        switch self {
        case .memory: Self.memoryServed ? .service : .notServed
        case .hooks: .notRead
        case .instructions, .channels, .connectors, .skills: .notServed
        }
    }
    /// The phone gateway forwards no memory route (iPhone/README.md#mac-service).
    private static var memoryServed: Bool {
        #if os(macOS)
        true
        #else
        false
        #endif
    }
    var subtitle: String {
        switch source {
        case .service: presentation.1
        case .notServed: "Unavailable: the Trusty service doesn’t provide this yet"
        case .notRead: "Unavailable: this app doesn’t read hooks yet"
        }
    }
    /// What the section's page says when it shows no data.
    func unavailable(for name: String) -> String {
        switch source {
        case .service: ""
        case .notServed: rawValue + " for " + name + " is unavailable because the Trusty service doesn’t provide it yet."
        case .notRead: "This app doesn’t read hooks on this Mac yet, so it can’t say whether " + name + " has any."
        }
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
            LocalAssistantPage(api: store.api, name: name, page: page) { self.page = nil }
        } else {
            VStack(spacing: 0) {
                WorkspaceHeader(title: AssistantName.display(name), subtitle: "Assistants", close: close) {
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

/// The installed console serves memory, projects and account settings; the other sections
/// stay local until each has a reviewed service route (WORKSPACE-SCOPE.md).
struct LocalAssistantPage: View {
    let api: ChatAPI
    let name: String
    let page: AssistantSection
    let close: () -> Void
    /// #14909: an open memory brings its own header, so this page's header and Escape step aside.
    @State private var memory: MemoryRow?

    var body: some View {
        VStack(spacing: 0) {
            if memory == nil {
                WorkspaceHeader(title: page.rawValue, subtitle: AssistantName.display(name), close: close) { EmptyView() }
                Divider()
            }
            // #14672: memory loads; every other section says why it shows nothing.
            if page.source == .service {
                MemoryBrowser(api: api, name: name, opened: $memory)
            } else {
                ContentUnavailableView(page.rawValue + " unavailable", systemImage: page.presentation.0,
                                       description: Text(page.unavailable(for: AssistantName.display(name))))
            }
        }
        // #14909: the page fills its space from the top, so Back sits where the header draws it.
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    }
}
