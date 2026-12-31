import SwiftUI

/// Why: #14672 the Mac showed one assistant behind a picker and said "No assistant available."
/// after a failed directory read, because `loadDirectory` sets `loaded` on failure too.
/// What: assistants the directory returned list, sorted, even beside an error; with none, an
/// error is `.failed`, never `.empty`; `.loading` only before the first answer.
/// Test: `AssistantSettingsTests.testDirectoryStatesStayDistinct`.
enum AssistantDirectoryState: Equatable {
    case loading, empty, failed(String)
    case listed([String])

    static func of(assistants: [String], loaded: Bool, error: String?) -> Self {
        if !assistants.isEmpty { return .listed(assistants.sorted()) }
        if let error { return .failed(error) }
        return loaded ? .empty : .loading
    }
}

/// Every assistant of the signed directory, each selectable, as the iPhone list shows them.
struct AssistantDirectoryList: View {
    let state: AssistantDirectoryState
    let selected: String?
    let threads: [ThreadItem]
    let select: (String) -> Void
    let retry: () -> Void

    var body: some View {
        switch state {
        case .loading: ProgressView("Loading assistants…").frame(maxHeight: .infinity)
        case .empty:
            ContentUnavailableView("No assistants", systemImage: "person.crop.circle",
                                   description: Text("The Trusty service lists no assistant for this account."))
        case .failed(let message):
            ContentUnavailableView {
                Label("Assistants couldn’t load", systemImage: "exclamationmark.triangle")
            } description: { Text(message) } actions: { Button("Retry", action: retry) }
        case .listed(let names):
            List(names, id: \.self) { name in
                let count = threads.filter { $0.assistant == name }.count
                Button { select(name) } label: {
                    AssetRow(title: AssistantName.display(name), subtitle: count.formatted() + (count == 1 ? " thread" : " threads"),
                             icon: name == selected ? "checkmark.circle.fill" : "person.crop.circle", disclosure: false)
                }.buttonStyle(.plain)
                    .listRowBackground(name == selected ? Foundry.card : Color.clear)
                    .accessibilityAddTraits(name == selected ? .isSelected : [])
                    .accessibilityIdentifier("settings.directory." + name)
            }.assetList()
        }
    }
}
