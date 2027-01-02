import SwiftUI

/// One row of the console's memory list (`GET …/{id}/memory`, #14068).
struct MemoryRow: Decodable, Identifiable, Equatable, Sendable {
    let drawer_id: String
    let preview: String
    let created_at: String?
    let drawer_type: String?
    let tags: [String]?
    var id: String { drawer_id }
}

/// Why: #14672 the memory browser reads the console's real list shape, not the proposed
/// `revision`/`entries` one.
/// What: `{instance, palace, state, limit, drawers}`; `checked` refuses another assistant's
/// list, a state that disagrees with its rows, and empty or repeated drawer IDs.
/// Test: `AssistantSettingsTests.testMemoryListDecodesTheConsoleShape`,
/// `AssistantSettingsTests.testMemoryListRefusesInconsistentAnswers`.
struct MemoryList: Decodable, Sendable {
    let instance: String
    let state: String
    let limit: Int?
    let drawers: [MemoryRow]

    var truncated: Bool { state == "truncated" }

    func checked(_ assistant: String) throws -> Self {
        let ids = drawers.map(\.drawer_id)
        let agrees = switch state {
        case "empty": drawers.isEmpty
        case "ok": !drawers.isEmpty
        case "truncated": true
        default: false
        }
        guard instance == assistant else { throw ChatError("The service returned another assistant’s memory.") }
        guard agrees, Set(ids).count == ids.count, ids.allSatisfy(MemoryDrawer.valid) else {
            throw ChatError("Trusty returned a memory list it couldn’t verify.")
        }
        return self
    }
}

/// One drawer in full (`GET …/{id}/memory/{drawer_id}`).
struct MemoryDrawer: Decodable, Sendable {
    struct Body: Decodable, Sendable {
        let drawer_id: String
        let content: String
        let created_at: String?
        let drawer_type: String?
        let tags: [String]?
    }
    let instance: String
    let drawer: Body

    /// The console's own rule: a hyphenated UUID, 36 characters.
    static func valid(_ id: String) -> Bool { id.count == 36 && UUID(uuidString: id) != nil }
}

/// Why: #14672 each state of the memory page must look different and say which applies.
/// What: `.listed` keeps whether the console cut the list; a cancelled load yields nil.
/// Test: `AssistantSettingsTests.testMemoryPageStates`.
enum MemoryPage: Equatable {
    case loading, empty, failed(String)
    case listed([MemoryRow], truncated: Bool)

    init(_ list: MemoryList) {
        self = list.drawers.isEmpty && !list.truncated ? .empty : .listed(list.drawers, truncated: list.truncated)
    }

    @MainActor static func load(_ read: @MainActor () async throws -> MemoryList) async -> MemoryPage? {
        do {
            let list = try await read()
            return Task.isCancelled ? nil : MemoryPage(list)
        } catch { return Task.isCancelled ? nil : .failed(error.localizedDescription) }
    }
}

extension ChatAPI {
    /// #14672: read-only; the gateway forwards no other memory verb.
    func memory(_ name: String) async throws -> MemoryList {
        let list: MemoryList = try await configuration([scope(name), "memory"])
        return try list.checked(name)
    }

    func memoryDrawer(_ name: String, id: String) async throws -> MemoryDrawer.Body {
        guard MemoryDrawer.valid(id) else { throw ChatError("Select a listed memory.") }
        let result: MemoryDrawer = try await configuration([scope(name), "memory", id])
        guard result.instance == name, result.drawer.drawer_id.lowercased() == id.lowercased() else {
            throw ChatError("The service returned a different memory.")
        }
        return result.drawer
    }

    /// The console's memory failure kinds (`memory_routes.rs`), in the app's words.
    static func memoryIssue(kind: String?, status: Int) -> String? {
        switch kind ?? "" {
        case "palace_missing": "This assistant has no memory palace yet."
        case "palace_refused": "Trusty refused this memory because it isn’t this assistant’s own."
        case "not_found": "That memory is no longer available. Reload the list."
        case "unavailable": "Memory isn’t answering. Try again shortly."
        case "timeout": "Memory took too long to answer. Try again."
        case "ta_failed": "Trusty couldn’t read this memory. Try again."
        default: status == 404 ? "This Mac service doesn’t read memory yet. Update Trusty Assistants." : nil
        }
    }
}

/// The selected assistant's memory, read-only: no control here writes or deletes a drawer.
struct MemoryBrowser: View {
    let api: ChatAPI
    let name: String
    /// The open memory, when the page around this list owns it (#14909).
    var opened: Binding<MemoryRow?>? = nil
    @State private var page = MemoryPage.loading
    @State private var attempt = 0
    @State private var ownOpen: MemoryRow?
    private var open: MemoryRow? {
        get { opened?.wrappedValue ?? ownOpen }
        nonmutating set { if let opened { opened.wrappedValue = newValue } else { ownOpen = newValue } }
    }

    var body: some View {
        // #14672: one container, so the read runs once per assistant; on a Group the task
        // attached to each branch and restarted the read at every state change.
        VStack(spacing: 0) {
            if let open {
                MemoryDrawerView(api: api, name: name, row: open) { self.open = nil }
            } else {
                switch page {
                case .loading: ProgressView("Loading memory…").frame(maxHeight: .infinity)
                case .empty:
                    ContentUnavailableView("No memories", systemImage: "brain",
                                           description: Text(AssistantName.display(name) + " has no saved memories to show."))
                case .failed(let message):
                    ContentUnavailableView {
                        Label("Memory couldn’t load", systemImage: "exclamationmark.triangle")
                    } description: { Text(message) } actions: { Button("Retry") { attempt += 1 } }
                case .listed(let rows, let truncated):
                    List {
                        if truncated { Text("Showing the first \(rows.count) memories.").font(.caption) }
                        ForEach(rows) { row in
                            Button { open = row } label: {
                                AssetRow(title: row.preview, subtitle: Self.detail(row.drawer_type, row.created_at, row.tags),
                                         icon: "brain", disclosure: true)
                            }.buttonStyle(.plain).listRowBackground(Foundry.card)
                        }
                    }.assetList()
                }
            }
        }.task(id: [name, String(attempt)]) {
            page = .loading
            if let next = await MemoryPage.load({ try await api.memory(name) }) { page = next }
        }
    }

    static func detail(_ type: String?, _ created: String?, _ tags: [String]?) -> String {
        let date = created.flatMap { ISO8601DateFormatter().date(from: $0) }?
            .formatted(date: .abbreviated, time: .shortened) ?? created
        return [type, date, tags?.isEmpty == false ? tags?.joined(separator: ", ") : nil]
            .compactMap { $0 }.joined(separator: " · ")
    }
}

private struct MemoryDrawerView: View {
    let api: ChatAPI
    let name: String
    let row: MemoryRow
    let close: () -> Void
    @State private var drawer: MemoryDrawer.Body?
    @State private var problem: String?
    @State private var attempt = 0

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: "Memory", subtitle: MemoryBrowser.detail(row.drawer_type, row.created_at, row.tags),
                            close: close) { EmptyView() }
            Divider()
            if let drawer {
                ScrollView {
                    Text(drawer.content).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(20)
                }
            } else if let problem {
                ContentUnavailableView {
                    Label("Memory couldn’t load", systemImage: "exclamationmark.triangle")
                } description: { Text(problem) } actions: { Button("Retry") { attempt += 1 } }
            } else {
                ProgressView("Loading memory…").frame(maxHeight: .infinity)
            }
        }.task(id: attempt) {
            problem = nil
            do {
                let result = try await api.memoryDrawer(name, id: row.drawer_id)
                try Task.checkCancellation()
                drawer = result
            } catch { if !Task.isCancelled { problem = error.localizedDescription } }
        }
    }
}
