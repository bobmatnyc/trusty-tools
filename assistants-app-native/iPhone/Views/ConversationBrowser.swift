import SwiftUI

struct ConversationBrowser: View {
    let threads: [ThreadItem]
    let needsInput: Set<ThreadKey>
    let selection: ThreadKey?
    let open: (ThreadItem) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var query = ""

    private var matches: [ThreadItem] {
        let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
        return threads.filter { item in
            term.isEmpty || [item.name, item.assistant, item.project].contains { $0.localizedStandardContains(term) }
        }
    }

    var body: some View {
        NavigationStack {
            List {
                ForEach(Dictionary(grouping: matches, by: \.project).sorted(by: { $0.key.localizedStandardCompare($1.key) == .orderedAscending }), id: \.key) { project, items in
                    Section(project) {
                        ForEach(items, id: \.key) { item in
                            Button { open(item) } label: {
                                HStack {
                                    VStack(alignment: .leading, spacing: 5) {
                                        Text(item.name).font(.headline).foregroundStyle(Foundry.text)
                                        Text(item.assistant).font(.caption).foregroundStyle(Foundry.secondary)
                                    }
                                    Spacer()
                                    if needsInput.contains(item.key) {
                                        Image(systemName: "1.circle.fill").accessibilityLabel("Needs your reply")
                                    }
                                    if item.key == selection { Image(systemName: "checkmark").accessibilityLabel("Selected") }
                                }.contentShape(Rectangle())
                            }.listRowBackground(Foundry.card)
                        }
                    }
                }
            }
            .scrollContentBackground(.hidden)
            .background(Foundry.canvas)
            .overlay { if matches.isEmpty { ContentUnavailableView.search(text: query) } }
            .navigationTitle("Conversations")
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Name, assistant, or project")
            .toolbar {
                ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
            }
        }
        .presentationDragIndicator(.visible)
    }
}
