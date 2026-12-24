import SwiftUI

struct ThreadSidebarRow: View {
    let store: ChatStore
    let thread: ThreadItem
    @State private var showingActions = false
    @State private var confirmingDelete = false
    @State private var projects: [String] = []
    @State private var issue: String?

    private var busy: Bool { store.busy.contains(thread.key) || store.editingThreads.contains(thread.key) }

    var body: some View {
        HStack {
            VStack(alignment: .leading, spacing: 4) {
                Text(thread.name).lineLimit(2)
                HStack {
                    Text(store.projectTitle(thread.project)).lineLimit(1)
                    if let date = thread.updated ?? thread.created {
                        Text(Date(timeIntervalSince1970: date), style: .date).fixedSize()
                    }
                }.font(.caption).foregroundStyle(Foundry.sidebarAccent)
            }
            Spacer(minLength: 2)
            Button { confirmingDelete = true } label: { Image(systemName: "trash") }
                .buttonStyle(.borderless).disabled(busy).help("Delete thread")
                .accessibilityLabel("Delete " + thread.name)
        }.padding(.vertical, 4)
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
            .simultaneousGesture(TapGesture().modifiers(.option).onEnded { showingActions = true })
            .contextMenu {
                Button("Add to Project…") { showingActions = true }
                Button("Delete Thread…", role: .destructive) { confirmingDelete = true }.disabled(busy)
            }
            .help("Option-click for thread actions")
            .popover(isPresented: $showingActions) {
                VStack(alignment: .leading, spacing: 10) {
                    Text(thread.name).font(.headline).lineLimit(2)
                    Menu("Add to Project") {
                        ForEach(projects, id: \.self) { project in
                            Button {
                                showingActions = false
                                Task {
                                    do { try await store.move(thread.key, to: project) }
                                    catch { store.directoryError = error.localizedDescription }
                                }
                            } label: {
                                if project == thread.project { Label(store.projectTitle(project), systemImage: "checkmark") }
                                else { Text(store.projectTitle(project)) }
                            }
                        }
                    }.disabled(busy || projects.isEmpty)
                    if let issue { Text(issue).font(.caption) }
                    Divider()
                    Button("Delete Thread…", role: .destructive) {
                        showingActions = false
                        confirmingDelete = true
                    }.disabled(busy)
                }.padding(14).frame(width: 220)
                .task {
                    projects = []
                    issue = nil
                    do { projects = try await store.api.projects(thread.assistant) }
                    catch { if !Task.isCancelled { issue = error.localizedDescription } }
                }
            }
            .alert("Delete “" + thread.name + "”?", isPresented: $confirmingDelete) {
                Button("Cancel", role: .cancel) {}
                Button("Delete", role: .destructive) {
                    Task {
                        do { try await store.delete(thread.key) }
                        catch { store.directoryError = error.localizedDescription }
                    }
                }
            } message: { Text("This removes the thread from the conversation list and discards its draft.") }
    }
}
