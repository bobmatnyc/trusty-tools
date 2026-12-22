import SwiftUI
import UniformTypeIdentifiers
import QuickLook

enum AssetTab: String, CaseIterable, Identifiable {
    case assistants = "Assistants", projects = "Projects", threads = "Threads", media = "Media"
    var id: Self { self }
    var symbol: String {
        switch self {
        case .assistants: "person.2"
        case .projects: "folder"
        case .threads: "bubble.left.and.bubble.right"
        case .media: "photo.on.rectangle"
        }
    }
}

enum ThreadOrder: String, CaseIterable {
    case modified = "Date", created = "Date created", name = "Name", project = "Project"

    func precedes(_ a: ThreadItem, _ b: ThreadItem) -> Bool {
        if self == .project {
            let comparison = a.project.localizedStandardCompare(b.project)
            if comparison != .orderedSame { return comparison == .orderedAscending }
        }
        if self == .modified || self == .created || self == .project {
            let left = self == .created ? a.created : (a.updated ?? a.created)
            let right = self == .created ? b.created : (b.updated ?? b.created)
            if left != right { return (left ?? -.infinity) > (right ?? -.infinity) }
        }
        let name = a.name.localizedStandardCompare(b.name)
        return name == .orderedSame ? (a.assistant, a.id) < (b.assistant, b.id) : name == .orderedAscending
    }
}

enum AssetFileOrder: String, CaseIterable {
    case shared = "Date shared", modified = "Last modified", created = "Date created", name = "Name"

    func date(_ file: WorkspaceFile) -> Date? {
        switch self {
        case .shared: file.submittedAt
        case .modified: file.modifiedAt
        case .created: file.createdAt
        case .name: nil
        }
    }
    func precedes(_ a: WorkspaceFile, _ b: WorkspaceFile) -> Bool {
        if a.isDirectory != b.isDirectory { return a.isDirectory }
        let left = date(a), right = date(b)
        if left != right { return (left ?? .distantPast) > (right ?? .distantPast) }
        let names = a.name.localizedStandardCompare(b.name)
        return names == .orderedSame ? a.id.lexicographicallyPrecedes(b.id) : names == .orderedAscending
    }
}

enum FileCategory: String, CaseIterable {
    case all = "All types", image = "Images", video = "Video", audio = "Audio", document = "Documents", other = "Other"

    init(_ file: WorkspaceFile) {
        let ext = (file.name as NSString).pathExtension.lowercased()
        let type = UTType(filenameExtension: ext)
        if type?.conforms(to: .image) == true { self = .image }
        else if type?.conforms(to: .movie) == true { self = .video }
        else if type?.conforms(to: .audio) == true { self = .audio }
        else if type?.conforms(to: .text) == true || ["md", "pdf", "doc", "docx", "xlsx", "pptx", "pages", "numbers", "key"].contains(ext) { self = .document }
        else { self = .other }
    }

    var icon: String {
        switch self {
        case .image: "photo"
        case .video: "film"
        case .audio: "waveform"
        case .all, .document, .other: "doc"
        }
    }
}

private struct ThreadLine: Identifiable {
    let item: ThreadItem
    let depth: Int
    let hasChildren: Bool
    var id: ThreadKey { item.key }

    /// A project filter can hide a parent. Promote its children to visible roots.
    static func outline(_ sorted: [ThreadItem], collapsed: Set<ThreadKey>) -> [ThreadLine] {
        let keys = Set(sorted.map(\.key))
        var children: [ThreadKey: [ThreadItem]] = [:]
        var roots: [ThreadItem] = []
        for item in sorted {
            let parent = item.parent.map { ThreadKey(assistant: item.assistant, thread: $0) }
            if let parent, parent != item.key, keys.contains(parent) {
                children[parent, default: []].append(item)
            } else { roots.append(item) }
        }
        var rows: [ThreadLine] = [], seen: Set<ThreadKey> = []
        func visit(_ item: ThreadItem, depth: Int, visible: Bool) {
            guard seen.insert(item.key).inserted else { return }
            let descendants = children[item.key] ?? []
            if visible {
                rows.append(ThreadLine(item: item, depth: depth, hasChildren: !descendants.isEmpty))
            }
            for child in descendants {
                visit(child, depth: depth + 1, visible: visible && !collapsed.contains(item.key))
            }
        }
        for root in roots { visit(root, depth: 0, visible: true) }
        // Remain navigable if imported threads have a cycle.
        for item in sorted where !seen.contains(item.key) { visit(item, depth: 0, visible: true) }
        return rows
    }
}

struct AssetsWorkspace: View {
    let store: ChatStore
    let lock: () -> Void
    let openChat: (ThreadKey) -> Void
    let openCanvas: (WorkspaceFile) -> Void
    let close: () -> Void

    @State private var tab = AssetTab.assistants
    @State private var showAccount = false
    @State private var editingAssistant: String?
    @State private var editingSection: AssistantSection?
    private var selectedName: String? {
        if let editingAssistant, store.assistants.contains(editingAssistant) { return editingAssistant }
        return store.activeAssistant
    }
    @State private var search = ""
    @State private var assistant: String?
    @State private var project: String?
    @State private var thread: ThreadKey?
    @State private var projectError: String?
    @State private var projectLoading = true
    @State private var showHidden = false
    @State private var configurationTarget: String?
    @State private var assistantDetail: String?
    @State private var sharing: WorkspaceFile?
    @State private var filing: ThreadItem?
    @State private var creatingProject = false
    @State private var projectDetail: ProjectConfiguration?
    @State private var order = ThreadOrder.modified
    @AppStorage("assets.threadHierarchy") private var hierarchy = false
    @State private var collapsed: Set<ThreadKey> = []
    @State private var revision = 0

    private var filteredThreads: [ThreadItem] {
        store.threads.filter { item in
            (tab == .threads ? item.assistant == (assistant ?? store.activeAssistant) : (assistant == nil || item.assistant == assistant)) && (project == nil || item.project == project)
        }
    }

    private func matches(_ values: String...) -> Bool {
        search.isEmpty || values.contains { $0.localizedStandardContains(search) }
    }

    private func projectTitle(_ id: String) -> String { store.projectTitle(id) }

    var body: some View {
        Group {
            if showAccount {
                WorkspaceSettings(store: store, close: { showAccount = false }, lock: lock)
            } else if let editingSection, let name = editingAssistant {
                if editingSection == .instructions {
                    InstructionEditor(api: store.api, name: name) { self.editingSection = nil }
                } else {
                    AssistantResources(api: store.api, name: name, page: editingSection) { self.editingSection = nil }
                }
            } else if let filing {
                ThreadProjectPicker(store: store, item: filing) { self.filing = nil }
            } else if creatingProject {
                NewProjectPane(api: store.api, close: { creatingProject = false }) { created in
                    store.ownedProjects.append(created)
                    search = ""
                    creatingProject = false
                    projectDetail = created
                }
            } else if let name = configurationTarget {
                AssistantProjectEditor(api: store.api, assistant: name) { configurationTarget = nil }
            } else if let detail = projectDetail {
                ProjectPane(store: store, item: detail, close: { projectDetail = nil }) { agent, destination in
                    projectDetail = nil
                    assistant = agent
                    project = detail.id
                    thread = nil
                    tab = destination
                }
            } else if let name = assistantDetail {
                AssistantPane(store: store, name: name, close: { assistantDetail = nil }) {
                    assistantDetail = nil
                    assistant = name
                    project = nil
                    thread = nil
                    tab = .threads
                }
            } else {
                ZStack {
                    directory.opacity(sharing == nil ? 1 : 0)
                        .allowsHitTesting(sharing == nil).accessibilityHidden(sharing != nil)
                    if let sharing {
                        MediaSharePane(store: store, file: sharing, close: { self.sharing = nil },
                                       refreshed: { revision += 1 }, openChat: openChat)
                    }
                }
            }
        }
        .foregroundStyle(Foundry.text).background(Foundry.canvas).tint(Foundry.accent)
        .onChange(of: tab) { _, _ in search = "" }
        .onChange(of: assistant) { _, _ in thread = nil }
        .onChange(of: project) { _, _ in thread = nil }
    }

    #if os(macOS)
    private var settingsSidebar: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button(action: close) { Label("Back to chat", systemImage: "chevron.backward") }
                .buttonStyle(.plain).foregroundStyle(Foundry.secondary)
            Text("Settings").font(.largeTitle.bold()).padding(.vertical, 12).accessibilityAddTraits(.isHeader)
            ForEach(AssetTab.allCases) { section in
                Button {
                    tab = section
                } label: {
                    Label(section.rawValue, systemImage: section.symbol)
                        .font(.body.weight(tab == section ? .semibold : .regular))
                        .frame(maxWidth: .infinity, alignment: .leading).padding(10)
                        .background(tab == section ? Foundry.card : Color.clear, in: RoundedRectangle(cornerRadius: 8))
                        .contentShape(Rectangle())
                }.buttonStyle(.plain)
                    .accessibilityAddTraits(tab == section ? .isSelected : [])
                    .accessibilityIdentifier("settings." + section.rawValue.lowercased())
            }
            Spacer()
            Divider()
            Button { showAccount = true } label: {
                Label("Account & devices", systemImage: "person.crop.circle")
            }.buttonStyle(.plain).padding(.vertical, 7)
            Button(action: lock) { Label("Lock session", systemImage: "lock") }
                .buttonStyle(.plain).foregroundStyle(Foundry.secondary)
        }.padding(20).frame(width: 218).background(Foundry.raised)
    }

    private var assistantSettings: some View {
        VStack(spacing: 0) {
            if let name = selectedName {
                Picker("Assistant", selection: Binding(get: { name }, set: { editingAssistant = $0 })) {
                    ForEach(store.assistants.sorted(), id: \.self) { Text($0).tag($0) }
                }.padding(.horizontal, 22).padding(.vertical, 12)
            }
            ScrollView {
                VStack(spacing: 1) {
                    ForEach(AssistantSection.available) { section in
                        Button {
                            editingAssistant = selectedName
                            editingSection = section
                        } label: {
                            AssetRow(title: section.rawValue, subtitle: section.presentation.1,
                                     icon: section.presentation.0, disclosure: true)
                            .padding(.horizontal, 15).padding(.vertical, 7)
                            .background(Foundry.card).contentShape(Rectangle())
                        }.buttonStyle(.plain).disabled(selectedName == nil)
                            .accessibilityIdentifier("settings.assistant." + section.rawValue.lowercased())
                    }
                }.background(Foundry.border).clipShape(RoundedRectangle(cornerRadius: 12))
                    .padding(.horizontal, 22).padding(.bottom, 16)
                if selectedName == nil && store.loaded { Text("No assistant available.") }
            }
        }
    }
    #endif

    private var directory: some View {
        HStack(spacing: 0) {
            #if os(macOS)
            settingsSidebar
            Divider()
            #endif
            directoryContent.frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .task(id: revision) { await store.loadDirectory() }
    }

    private var directoryContent: some View {
        VStack(spacing: 0) {
            #if os(macOS)
            HStack {
                Text(tab.rawValue).font(.title.bold()).accessibilityAddTraits(.isHeader)
                Spacer()
                Button { revision += 1 } label: { Image(systemName: "arrow.clockwise") }
                    .buttonStyle(.plain).accessibilityLabel("Refresh settings")
            }.padding(.horizontal, 22).padding(.vertical, 16)
            if tab != .assistants {
                searchBox.padding(.horizontal, 20).padding(.bottom, 10)
            }
            Divider()
            #else

            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Button(action: close) { Label("Chat", systemImage: "chevron.backward") }
                        .buttonStyle(.borderless).accessibilityLabel("Back to chat")
                    Spacer()
                    Button { revision += 1 } label: { Image(systemName: "arrow.clockwise") }
                        .buttonStyle(.borderless).accessibilityLabel("Refresh configuration")
                }
                Text("Settings").font(.largeTitle.bold()).accessibilityAddTraits(.isHeader)
                Picker("Configuration", selection: $tab) {
                    ForEach(AssetTab.allCases) { Text($0.rawValue).tag($0) }
                }.pickerStyle(.segmented).labelsHidden()
                searchBox
            }.padding(.horizontal, 18).padding(.vertical, 12)
            Divider()
            #endif
            if let issue = store.directoryError {
                AssetFailure(message: issue) { revision += 1 }
            }
            switch tab {
            case .assistants:
                #if os(macOS)
                assistantSettings
                #else
                assistantsView
                #endif
            case .projects: projectsView
            case .threads: threadsView
            case .media:
                WorkspaceMedia(store: store, threads: filteredThreads, allThreads: store.threads,
                               thread: $thread, search: search,
                               revision: revision, filters: { scopeMenu }, share: { sharing = $0 }, openCanvas: openCanvas)
            }
        }
    }

    private var searchBox: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass").foregroundStyle(Foundry.secondary)
            TextField("Search " + tab.rawValue.lowercased(), text: $search)
                .textFieldStyle(.plain).accessibilityLabel("Search " + tab.rawValue.lowercased())
            if !search.isEmpty {
                Button { search = "" } label: { Image(systemName: "xmark.circle.fill") }
                    .buttonStyle(.plain).accessibilityLabel("Clear search")
            }
        }.padding(9).background(Foundry.raised, in: RoundedRectangle(cornerRadius: 9))
    }

    private var assistantsView: some View {
        let items = store.assistants.filter { matches($0) }
        return List {
            ForEach(items, id: \.self) { name in
                Button {
                    assistantDetail = name
                } label: {
                    let count = store.threads.filter { $0.assistant == name }.count
                    AssetRow(title: name, subtitle: count.formatted() + (count == 1 ? " thread" : " threads"),
                             icon: "person.crop.circle", disclosure: true)
                }.buttonStyle(.plain).listRowBackground(Foundry.card)
            }
        }.assetList().overlay { emptyState(items.isEmpty, loading: !store.loaded, title: "No assistants") }
    }

    private var projectsView: some View {
        let items = store.ownedProjects.filter {
            (!$0.hidden || showHidden) && matches($0.title, $0.roots.joined(separator: " "), $0.assistants.joined(separator: " "))
        }.sorted { $0.title.localizedStandardCompare($1.title) == .orderedAscending }
        let unfiled = store.threads.filter { $0.project == "Unsorted" }
        return VStack(spacing: 0) {
            HStack {
                Button("New project", systemImage: "plus") { creatingProject = true }
                    .disabled(projectLoading || projectError != nil)
                Toggle("Show hidden", isOn: $showHidden).toggleStyle(.button)
                Spacer()
                if !store.assistants.isEmpty {
                    Menu("Assistant folders") {
                        ForEach(store.assistants.sorted(), id: \.self) { name in
                            Button(name) { configurationTarget = name }
                        }
                    }
                }
            }.padding(.horizontal, 18).padding(.vertical, 10)
            if let projectError { AssetFailure(message: projectError) { revision += 1 } }
            if projectLoading { ProgressView("Loading projects…").padding() }
            List {
                if !projectLoading && projectError == nil {
                    Section("My projects") {
                        if items.isEmpty {
                            Text(store.ownedProjects.isEmpty ? "Create your first project to choose folders and assign assistants." : "No matching projects.")
                        }
                        ForEach(items) { item in
                            let count = item.roots.count == 1 ? "1 folder" : "\(item.roots.count) folders"
                            let names = item.assistants.isEmpty ? "No assistants assigned" : item.assistants.sorted().joined(separator: ", ")
                            Button { projectDetail = item } label: {
                                AssetRow(title: item.title, subtitle: count + " · " + names,
                                         icon: item.hidden ? "eye.slash" : "folder", disclosure: true)
                            }.buttonStyle(.plain).listRowBackground(Foundry.card)
                        }
                    }
                }
                if !unfiled.isEmpty && search.isEmpty {
                    Section("Unfiled threads") {
                        ForEach(Set(unfiled.map(\.assistant)).sorted(), id: \.self) { name in
                            Button {
                                assistant = name
                                project = "Unsorted"
                                thread = nil
                                tab = .threads
                            } label: {
                                AssetRow(title: name, subtitle: "\(unfiled.filter { $0.assistant == name }.count) unfiled",
                                         icon: "tray", disclosure: true)
                            }.buttonStyle(.plain)
                        }
                    }
                }
            }.assetList()
        }.task(id: revision) {
            projectLoading = true
            projectError = nil
            defer { if !Task.isCancelled { projectLoading = false } }
            do {
                let result = try await store.api.ownedProjects()
                try Task.checkCancellation()
                store.ownedProjects = result
            } catch { if !Task.isCancelled { projectError = error.localizedDescription } }
        }
    }

    private var scopeMenu: some View {
        Menu {
            Picker("Assistant", selection: $assistant) {
                if tab == .media { Text("All assistants").tag(nil as String?) }
                else { Text(store.activeAssistant ?? "Current assistant").tag(nil as String?) }
                ForEach(store.assistants.sorted(), id: \.self) { Text($0).tag(Optional($0)) }
            }
            Picker("Project", selection: $project) {
                Text("All projects").tag(nil as String?)
                ForEach(Set(store.threads.map(\.project)).sorted(), id: \.self) {
                    Text(projectTitle($0)).tag(Optional($0))
                }
            }
            if tab == .media {
                Picker("Thread", selection: $thread) {
                    Text("All threads").tag(nil as ThreadKey?)
                    ForEach(filteredThreads, id: \.key) { Text($0.name).tag(Optional($0.key)) }
                }
            }
            if assistant != nil || project != nil || thread != nil {
                Button("Clear filters") { assistant = nil; project = nil; thread = nil }
            }
        } label: {
            let count = [assistant != nil, project != nil, tab == .media && thread != nil].filter { $0 }.count
            Label(count > 0 ? "Filters (\(count))" : "Filters", systemImage: "line.3.horizontal.decrease")
        }
    }

    private var threadsView: some View {
        let items = filteredThreads.filter { matches($0.name, $0.assistant, projectTitle($0.project)) }.sorted(by: order.precedes)
        return VStack(spacing: 0) {
            HStack {
                scopeMenu
                Text(assistant ?? store.activeAssistant ?? "").fontWeight(.semibold)
                Menu {
                    Picker("Order", selection: Binding(get: { order }, set: { order = $0; hierarchy = false })) {
                        ForEach(ThreadOrder.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                    }
                } label: { Label(order.rawValue, systemImage: "arrow.up.arrow.down") }
                Spacer()
                Button { hierarchy.toggle() } label: {
                    Image(systemName: hierarchy ? "list.bullet.indent" : "list.bullet")
                }.accessibilityLabel(hierarchy ? "Switch to flat thread list" : "Switch to thread hierarchy")
                    .help(hierarchy ? "Switch to flat thread list" : "Switch to thread hierarchy")
            }.buttonStyle(.borderless).controlSize(.small).padding(.horizontal, 16).padding(.vertical, 9)
            List {
                if hierarchy || order == .project {
                    ForEach(Set(items.map(\.assistant)).sorted(), id: \.self) { agent in
                        let byProject = Dictionary(grouping: items.filter { $0.assistant == agent }, by: \.project)
                        ForEach(byProject.keys.sorted(), id: \.self) { name in
                            Section(agent + " · " + projectTitle(name)) {
                                if hierarchy {
                                    ForEach(ThreadLine.outline(byProject[name] ?? [], collapsed: collapsed)) { line in threadRow(line) }
                                } else {
                                    ForEach(byProject[name] ?? [], id: \.key) { item in
                                        threadRow(ThreadLine(item: item, depth: 0, hasChildren: false))
                                    }
                                }
                            }
                        }
                    }
                } else {
                    ForEach(items, id: \.key) { item in threadRow(ThreadLine(item: item, depth: 0, hasChildren: false)) }
                }
            }.assetList().overlay { emptyState(items.isEmpty, loading: !store.loaded, title: "No matching threads") }
        }
    }

    private func threadRow(_ line: ThreadLine) -> some View {
        let item = line.item
        let stamp = order == .created ? item.created : (item.updated ?? item.created)
        return HStack(spacing: 6) {
            if line.hasChildren {
                Button {
                    if collapsed.contains(line.id) { collapsed.remove(line.id) } else { collapsed.insert(line.id) }
                } label: { Image(systemName: collapsed.contains(line.id) ? "chevron.right" : "chevron.down").frame(width: 24, height: 30) }
                    .buttonStyle(.borderless).accessibilityLabel(collapsed.contains(line.id) ? "Expand branches" : "Collapse branches")
            } else if hierarchy {
                Color.clear.frame(width: 24, height: 1).accessibilityHidden(true)
            }
            Button { openChat(item.key) } label: {
                let parts = [hierarchy || order == .project ? nil : item.assistant + " · " + projectTitle(item.project),
                             stamp.map { Date(timeIntervalSince1970: $0).formatted(date: .abbreviated, time: .shortened) }]
                AssetRow(title: item.name, subtitle: parts.compactMap { $0 }.joined(separator: " · "),
                         icon: item.parent == nil ? "bubble.left" : "arrow.triangle.branch", disclosure: true)
            }.buttonStyle(.plain)
            Button { filing = item } label: {
                Image(systemName: "folder").frame(width: 32, height: 32)
            }.buttonStyle(.borderless).help("File thread").accessibilityLabel("File " + item.name)
                .disabled(store.busy.contains(item.key) || store.editingThreads.contains(item.key))
        }.padding(.leading, CGFloat(min(line.depth, 5)) * 14).listRowBackground(Foundry.card)
    }

    @ViewBuilder private func emptyState(_ empty: Bool, loading: Bool, title: String) -> some View {
        if empty {
            if loading { ProgressView() }
            else { ContentUnavailableView(title, systemImage: "magnifyingglass") }
        }
    }
}

struct AssetRow: View {
    let title: String
    let subtitle: String?
    let icon: String
    let disclosure: Bool
    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: icon).foregroundStyle(Foundry.accent).frame(width: 22)
            VStack(alignment: .leading, spacing: 3) {
                Text(title).lineLimit(2).font(.body.weight(.medium))
                if let subtitle, !subtitle.isEmpty { Text(subtitle).font(.caption).foregroundStyle(Foundry.secondary).lineLimit(2) }
            }
            Spacer(minLength: 4)
            if disclosure { Image(systemName: "chevron.right").font(.caption).foregroundStyle(Foundry.secondary) }
        }.padding(.vertical, 4).contentShape(Rectangle())
    }
}

struct AssetFailure: View {
    let message: String
    let retry: () -> Void
    var body: some View {
        HStack {
            Label(message, systemImage: "exclamationmark.circle").font(.callout)
            Spacer()
            Button("Retry", action: retry)
        }.padding(10).background(Foundry.raised)
    }
}

extension View {
    func assetList() -> some View {
        listStyle(.plain).scrollContentBackground(.hidden).background(Foundry.canvas)
    }
}
