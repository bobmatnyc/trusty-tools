import SwiftUI

/// Thread labels describe use, not permission to read a project.
struct ProjectPane: View {
    let store: ChatStore
    let item: ProjectConfiguration
    let close: () -> Void
    let browse: (String?, AssetTab) -> Void
    @State private var config: ProjectConfiguration?
    @State private var errorText: String?
    @State private var saving = false
    @State private var revision = 0
    @State private var root = ""
    @State private var title = ""
    @State private var removing: String?
    @State private var confirmAdd = false
    @State private var discard = false
    private var dirty: Bool { !root.isEmpty || (config != nil && title != config?.title) }
    private func leave() { if dirty { discard = true } else { close() } }

    @State private var pendingAssistant: String?
    @State private var section = SectionName.roots
    private enum SectionName: String, CaseIterable {
        case roots = "File roots", assistants = "Assistants", skills = "Skills", details = "Details"
    }

    static func emptyRootsMessage(_ configuration: ProjectConfiguration?) -> String? {
        guard let configuration, configuration.roots.isEmpty else { return nil }
        return "No registered folder for this project."
    }

    private var threads: [ThreadItem] { store.threads.filter { $0.project == item.id } }
    private var names: [String] { Set(threads.map(\.assistant)).sorted() }

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: config?.title ?? item.title, subtitle: "Projects", close: leave) {
                Button("Media") { browse(nil, .media) }.disabled(dirty)
            }
            Picker("Project settings", selection: $section) {
                ForEach(SectionName.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }.pickerStyle(.segmented).labelsHidden().padding(.horizontal, 18).padding(.bottom, 12)
            Divider()
            if let errorText { AssetFailure(message: errorText) { revision += 1 } }
            else if config == nil { ProgressView().padding() }
            Form {
                switch section {
                case .details:
                    if let config {
                        Section("Project name") {
                            TextField("Name", text: $title)
                            Button("Save name") { update(["action":"rename", "title":cleanTitle]) }
                                .disabled(cleanTitle.isEmpty || cleanTitle == config.title)
                        }
                        Section("Visibility") {
                            Text("Hiding a project keeps its folders and assistant access unchanged.")
                            Button(config.hidden ? "Show project" : "Hide project") {
                                update(["action":config.hidden ? "show" : "hide"])
                            }
                        }
                    }
                case .roots:
                    if let config { folders(config) }
                case .assistants:
                    Section("Assistants with threads here") {
                        if names.isEmpty { Text("No conversations in this project yet.") }
                        ForEach(names, id: \.self) { name in
                            Button { browse(name, .threads) } label: {
                                AssetRow(title: AssistantName.display(name), subtitle: "\(threads.filter { $0.assistant == name }.count) conversations",
                                         icon: "bubble.left", disclosure: true) // #14907
                            }.buttonStyle(.plain).disabled(dirty)
                        }
                    }
                    if let config {
                        Section("Assigned assistants") {
                            Text("Assigned assistants can access the folders in this project. Choose an assistant to change access.")
                            ForEach(Set(store.assistants + config.assistants).sorted(), id: \.self) { name in
                                let on = config.assistants.contains(name)
                                Button { pendingAssistant = name } label: {
                                    Label(AssistantName.display(name), systemImage: on ? "checkmark.circle.fill" : "circle") // #14907
                                }.accessibilityValue(on ? "Associated" : "Not associated")
                                if pendingAssistant == name {
                                    let shown = AssistantName.display(name) // #14907: the update body below keeps the id.
                                    Text(on ? "Remove \(shown) from \(config.title)?" : "Give \(shown) access to \(config.title) and its folders?")
                                    HStack {
                                        Button("Cancel") { pendingAssistant = nil }
                                        Button(on ? "Remove" : "Associate") {
                                            pendingAssistant = nil
                                            update(["action": on ? "unlink" : "link", "assistant": name])
                                        }
                                    }.buttonStyle(.borderless)
                                }
                            }
                        }
                    }
                case .skills:
                    Section("Skills in the project tree") {
                        if let skills = config?.skills {
                            if skills.isEmpty { Text("No skills in this project.") }
                            ForEach(skills, id: \.path) { skill in
                                VStack(alignment: .leading) {
                                    Text(skill.name).font(.headline)
                                    if let description = skill.description { Text(description) }
                                    Text(skill.path).font(.caption).foregroundStyle(Foundry.secondary)
                                }
                            }
                        } else if config != nil { Text("Project skills are unavailable on this service.") }
                    }
                }
            }.formStyle(.grouped).scrollContentBackground(.hidden)
        }.disabled(saving)
        .workspaceDecision("Leave without saving your edits?", active: discard) {
            Button("Keep editing") { discard = false }
            Button("Discard", role: .destructive, action: close)
        }
        .task(id: revision) {
            let edited = config != nil && title != config?.title
            errorText = nil; pendingAssistant = nil; removing = nil; confirmAdd = false; config = nil
            do {
                let value = try await store.api.projectConfiguration(item.id)
                try Task.checkCancellation()
                config = value
                if !edited { title = value.title }
            } catch { if !Task.isCancelled { errorText = error.localizedDescription } }
        }
    }

    private var cleanTitle: String { title.trimmingCharacters(in: .whitespacesAndNewlines) }

    @ViewBuilder private func folders(_ config: ProjectConfiguration) -> some View {
        Section("File roots") {
            if let message = Self.emptyRootsMessage(config) { Text(message) }
            ForEach(config.roots, id: \.self) { path in
                HStack {
                    Label(path, systemImage: "folder").textSelection(.enabled)
                    Spacer()
                    Button("Remove") { removing = path; confirmAdd = false }
                }.buttonStyle(.borderless)
                if removing == path {
                    Text("Remove this folder from the project? Its files will stay on disk.")
                    HStack {
                        Button("Cancel") { removing = nil }
                        Button("Remove folder", role: .destructive) { update(["action":"remove-root","path":path]) }
                    }.buttonStyle(.borderless)
                }
            }
        }
        Section("Add a folder") {
            TextField("Absolute folder path on your Mac", text: $root)
                .onChange(of: root) { _, _ in confirmAdd = false }
            if confirmAdd {
                Text(config.assistants.isEmpty ? "Add this folder to the project?" :
                     "This folder will be available to " + config.assistants.sorted().map(AssistantName.display).joined(separator: ", ") + ".") // #14907
                HStack {
                    Button("Cancel") { confirmAdd = false }
                    Button("Confirm folder") { update(["action":"add-root", "path":root]) }
                }.buttonStyle(.borderless)
            } else {
                Button("Add folder") { confirmAdd = true; removing = nil }
                    .disabled(!root.hasPrefix("/") || root == "/" || config.roots.contains(root))
            }
        }
    }

    private func update(_ change: [String: String]) {
        guard let config, !saving else { return }
        saving = true
        Task {
            defer { saving = false }
            do {
                self.config = try await store.api.projectConfiguration(item.id, change: change.merging(["revision":config.revision]) { _, new in new })
                if change["action"] == "add-root" { root = "" }
                if change["action"] == "rename" { title = self.config?.title ?? title }
                pendingAssistant = nil; confirmAdd = false; removing = nil
                errorText = nil
            } catch { errorText = error.localizedDescription }
        }
    }
}

struct NewProjectPane: View {
    let api: ChatAPI
    let close: () -> Void
    let created: (ProjectConfiguration) -> Void
    @State private var title = ""
    @State private var saving = false
    @State private var issue: String?
    @State private var discard = false

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: "New project", subtitle: "Projects", close: {
                if title.isEmpty { close() } else { discard = true }
            }) {
                Button("Create") {
                    guard !saving else { return }
                    saving = true
                    Task {
                        defer { saving = false }
                        do { created(try await api.createProject(title)) }
                        catch { issue = error.localizedDescription }
                    }
                }.disabled(title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            Divider()
            Form {
                Section("Project name") {
                    TextField("Name", text: $title)
                    Text("Next, choose folders and assign assistants. Only assistants you assign will have project access.")
                    if let issue { Text(issue).foregroundStyle(.red) }
                    if saving { ProgressView("Creating project…") }
                }
            }.formStyle(.grouped).scrollContentBackground(.hidden)
        }.disabled(saving)
        .workspaceDecision("Discard this project name?", active: discard) {
            Button("Keep editing") { discard = false }
            Button("Discard", role: .destructive, action: close)
        }
    }
}

struct ThreadProjectPicker: View {
    let store: ChatStore
    let item: ThreadItem
    let close: () -> Void
    @State private var destinations: [String] = []
    @State private var chosen: String?
    @State private var issue: String?
    @State private var loading = true
    @State private var saving = false
    @State private var attempt = 0

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: "File thread", subtitle: item.name, close: close) {
                Button("Move") {
                    guard let chosen, destinations.contains(chosen), chosen != item.project else { return }
                    saving = true
                    Task {
                        defer { saving = false }
                        do {
                            try await store.move(item.key, to: chosen)
                            close()
                        } catch { issue = error.localizedDescription }
                    }
                }.disabled(chosen == nil || chosen == item.project || loading)
            }
            Divider()
            if let issue { AssetFailure(message: issue) { attempt += 1 } }
            if loading { ProgressView().padding() }
            List {
                Section("Available to " + AssistantName.display(item.assistant)) { // #14907
                    ForEach(destinations, id: \.self) { id in
                        Button { chosen = id } label: {
                            AssetRow(title: store.projectTitle(id), subtitle: id == item.project ? "Current location" : nil,
                                     icon: (chosen ?? item.project) == id ? "checkmark.circle.fill" : "circle", disclosure: false)
                        }.buttonStyle(.plain)
                    }
                    if !loading && issue == nil && destinations.isEmpty { Text("No destinations available.") }
                }
            }.assetList()
        }.disabled(saving)
        .task(id: attempt) {
            loading = true; issue = nil; chosen = nil; destinations = []
            defer { loading = false }
            do {
                let ids = try await store.api.projects(item.assistant)
                try Task.checkCancellation()
                destinations = ids.sorted { store.projectTitle($0).localizedStandardCompare(store.projectTitle($1)) == .orderedAscending }
            } catch { if !Task.isCancelled { issue = error.localizedDescription } }
        }
    }
}
