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
            if page == .instructions {
                InstructionEditor(api: store.api, name: name) { self.page = nil }
            } else {
                AssistantResources(api: store.api, name: name, page: page) { self.page = nil }.id(page)
            }
        } else {
            VStack(spacing: 0) {
                WorkspaceHeader(title: name, subtitle: "Assistants", close: close) {
                    Button("Threads", action: threads)
                }
                Divider()
                List(AssistantSection.available) { item in
                    Button { page = item } label: {
                        AssetRow(title: item.rawValue, subtitle: item.presentation.1,
                                 icon: item.presentation.0, disclosure: true)
                    }.buttonStyle(.plain).listRowBackground(Foundry.card)
                }.assetList()
            }
        }
    }
}

struct AssistantResources: View {
    let api: ChatAPI
    let name: String
    let page: AssistantSection
    let close: () -> Void
    @State private var query = ""
    @State private var snapshot: AssistantResourcesResponse?
    @State private var errorText: String?
    @State private var busy = false
    @State private var revision = 0
    @State private var selected: ResourceEntry?
    @State private var confirm: ResourceEntry?

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: selected?.title ?? page.rawValue, subtitle: name, close: {
                if selected != nil { selected = nil } else { close() }
            }) {
                if selected == nil && page != .hooks {
                    Button("Refresh", systemImage: "arrow.clockwise") { revision += 1 }.labelStyle(.iconOnly)
                }
            }.disabled(busy)
            Divider()
            if page == .hooks {
                ContentUnavailableView("No Local Hooks", systemImage: "bolt",
                    description: Text("There are no automations configured for " + name + " on this Mac."))
            } else if let selected {
                ScrollView {
                    Text(selected.detail ?? selected.title).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(24)
                }
            } else {
                Form {
                    if page == .connectors {
                        Section { Text("Connectors are registered once in Trusty. Access here applies only to " + name + ".") }
                    }
                    if let errorText { AssetFailure(message: errorText) { revision += 1 } }
                    if let snapshot {
                        TextField("Search " + page.rawValue.lowercased(), text: $query)
                        let rows = snapshot.entries.filter { query.isEmpty || ($0.title + " " + ($0.detail ?? "")).localizedStandardContains(query) }
                        Section {
                            if rows.isEmpty { Text(query.isEmpty ? "No entries yet." : "No matching results.").foregroundStyle(Foundry.secondary) }
                            ForEach(rows) { row in
                                HStack {
                                    Button { selected = row } label: {
                                        AssetRow(title: row.title, subtitle: row.detail, icon: page.presentation.0, disclosure: true)
                                    }.buttonStyle(.plain)
                                    if page == .skills, let enabled = row.enabled {
                                        Toggle("Enable " + row.title + " for " + name, isOn: Binding(
                                            get: { enabled }, set: { value in
                                                Task { await change(row, value, snapshot.revision) }
                                            }))
                                            .labelsHidden().toggleStyle(.switch)
                                            .disabled(busy || snapshot.revision.isEmpty)
                                    } else if page == .connectors, let granted = row.granted {
                                        Button(granted ? "Revoke" : "Grant access") { confirm = row }
                                            .disabled(busy || snapshot.revision.isEmpty)
                                    }
                                }
                                if confirm?.id == row.id, let granted = row.granted {
                                    VStack(alignment: .leading, spacing: 10) {
                                        Text((granted ? "Remove " : "Allow ") + name + "’s access to " + row.title + "?")
                                        HStack {
                                            Button("Cancel") { confirm = nil }
                                            Button("Confirm") { Task { await change(row, !granted, snapshot.revision) } }
                                        }
                                    }.disabled(busy)
                                }
                            }
                        }
                    } else if errorText == nil { ProgressView() }
                    if page == .channels { Section("Accounts") { AssistantSignIns(api: api, assistant: name) } }
                }.formStyle(.grouped).scrollContentBackground(.hidden)
            }
        }
        .task(id: revision) {
            guard page != .hooks else { return }
            snapshot = nil; confirm = nil; errorText = nil
            do {
                let fresh = try await api.resources(name, page)
                try Task.checkCancellation()
                snapshot = fresh
            } catch { if !Task.isCancelled { errorText = error.localizedDescription } }
        }
    }

    private func change(_ row: ResourceEntry, _ grant: Bool, _ version: String) async {
        guard !busy else { return }
        busy = true
        defer { busy = false; confirm = nil }
        do {
            errorText = nil
            if page == .connectors {
                try await api.changeAccess(name, id: row.id, grant: grant, revision: version)
                revision += 1
            } else if let snapshot {
                self.snapshot = try await api.setEnabled(name, page, snapshot: snapshot, id: row.id, enabled: grant)
            }
        } catch { errorText = error.localizedDescription }
    }
}

struct InstructionEditor: View {
    let api: ChatAPI
    let name: String
    let close: () -> Void
    @State private var original: InstructionText?
    @State private var text = ""
    @State private var goal = ""
    @State private var proposal: String?
    @State private var issue: String?
    @State private var working = false
    @State private var leaving = false
    @State private var revision = 0
    @State private var saved = false
    private var dirty: Bool { text != (original?.text ?? "") || proposal != nil || !goal.isEmpty }

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: "Instructions", subtitle: name, close: {
                if dirty { leaving = true } else { close() }
            }) {
                if saved { Text("Saved").foregroundStyle(Foundry.secondary) }
                Button("Save") { Task { await update(suggest: false) } }
                    .disabled(original == nil || proposal != nil || text == original?.text || text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || text.utf8.count > 65536)
            }
            Divider()
            if leaving {
                HStack {
                    Text("Leave without saving your edits?")
                    Spacer()
                    Button("Keep editing") { leaving = false }
                    Button("Discard", role: .destructive, action: close)
                }.padding()
            }
            if let issue {
                if original == nil { AssetFailure(message: issue) { revision += 1 } }
                else { Text(issue).textSelection(.enabled).padding() }
            }
            if working { ProgressView().controlSize(.small).padding(6) }
            if original != nil {
                VStack(alignment: .leading, spacing: 12) {
                    Text("How should \(name) respond?").font(.headline)
                    TextEditor(text: $text).scrollContentBackground(.hidden).padding(10)
                        .background(Foundry.card, in: RoundedRectangle(cornerRadius: 10))
                        .accessibilityLabel("Inference instructions").disabled(proposal != nil)
                        .onChange(of: text) { _, _ in saved = false }
                    if let proposal {
                        Text("Suggested revision").font(.headline)
                        ScrollView { Text(proposal).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading) }
                            .frame(maxHeight: .infinity)
                        HStack {
                            Button("Keep original") { self.proposal = nil }
                            Button("Use revision") { text = proposal; self.proposal = nil; goal = "" }
                        }
                    } else {
                        HStack {
                            TextField("Describe a change for the assistant to draft", text: $goal, axis: .vertical)
                                .lineLimit(1...4)
                            Button("Suggest revision") { Task { await update(suggest: true) } }
                                .disabled(goal.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        }
                    }
                }.padding(20)
            } else { Spacer() }
        }.disabled(working)
        .task(id: revision) { await update(suggest: false, load: true) }
    }

    private func update(suggest: Bool, load: Bool = false) async {
        guard !working else { return }
        working = true; issue = nil
        defer { working = false }
        do {
            let result = try await api.instructions(name, current: load ? nil : original, text: text, goal: suggest ? goal : nil)
            if suggest { proposal = result.text }
            else { original = result; text = result.text; saved = !load }
        } catch { if !Task.isCancelled { issue = error.localizedDescription } }
    }
}
