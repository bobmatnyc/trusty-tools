import SwiftUI
import UniformTypeIdentifiers
import QuickLook

private enum AssetTab: String, CaseIterable, Identifiable {
    case assistants = "Assistants", projects = "Projects", threads = "Threads", media = "Media"
    var id: Self { self }
}

enum ThreadOrder: String, CaseIterable {
    case modified = "Date", created = "Date created", name = "Name", project = "Project"

    func precedes(_ a: ThreadItem, _ b: ThreadItem) -> Bool {
        if self == .project {
            let comparison = a.project.localizedStandardCompare(b.project)
            if comparison != .orderedSame { return comparison == .orderedAscending }
        }
        if self == .modified || self == .created {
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
    let openChat: (ThreadKey) -> Void
    let openCanvas: (WorkspaceFile) -> Void
    let close: () -> Void

    @State private var tab = AssetTab.assistants
    @State private var search = ""
    @State private var assistant: String?
    @State private var project: String?
    @State private var thread: ThreadKey?
    private var projects: [WorkspaceProject] { store.projects ?? [] }
    private struct ConfigurationTarget: Identifiable { let id: String }
    @State private var configurationTarget: ConfigurationTarget?
    @State private var projectDetail: WorkspaceProject?
    @State private var order = ThreadOrder.modified
    @AppStorage("assets.threadHierarchy") private var hierarchy = true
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

    private func projectTitle(_ id: String) -> String { projects.first { $0.name == id }?.title ?? id }

    var body: some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Button(action: close) { Label("Chat", systemImage: "chevron.backward") }
                        .buttonStyle(.borderless).accessibilityLabel("Back to chat")
                    Spacer()
                    Button { revision += 1 } label: { Image(systemName: "arrow.clockwise") }
                        .buttonStyle(.borderless).accessibilityLabel("Refresh assets")
                }
                Text("Assets").font(.largeTitle.bold()).accessibilityAddTraits(.isHeader)
                Picker("Assets", selection: $tab) {
                    ForEach(AssetTab.allCases) { Text($0.rawValue).tag($0) }
                }.pickerStyle(.segmented).labelsHidden()
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass").foregroundStyle(Foundry.secondary)
                    TextField("Search " + tab.rawValue.lowercased(), text: $search)
                        .textFieldStyle(.plain).accessibilityLabel("Search " + tab.rawValue.lowercased())
                    if !search.isEmpty {
                        Button { search = "" } label: { Image(systemName: "xmark.circle.fill") }
                            .buttonStyle(.plain).accessibilityLabel("Clear search")
                    }
                }.padding(9).background(Foundry.raised, in: RoundedRectangle(cornerRadius: 9))
            }.padding(.horizontal, 18).padding(.vertical, 12)
            Divider()
            if let issue = store.directoryError {
                AssetFailure(message: issue) { revision += 1 }
            }
            switch tab {
            case .assistants: assistantsView
            case .projects: projectsView
            case .threads: threadsView
            case .media:
                WorkspaceMedia(api: store.api, threads: filteredThreads, allThreads: store.threads,
                               thread: $thread, search: search,
                               revision: revision, filters: { scopeMenu }, openCanvas: openCanvas)
            }
        }
        .foregroundStyle(Foundry.text).background(Foundry.canvas).tint(Foundry.accent)
        .task(id: revision) {
            await store.loadDirectory()
        }
        .onChange(of: tab) { _, _ in search = "" }
        .onChange(of: assistant) { _, _ in thread = nil }
        .onChange(of: project) { _, _ in thread = nil }
        .sheet(item: $projectDetail) { detail in projectSheet(detail) }
        .sheet(item: $configurationTarget) { target in
            AssistantProjectEditor(api: store.api, assistant: target.id) { configurationTarget = nil }
        }
    }

    private var assistantsView: some View {
        let items = store.assistants.filter { matches($0) }
        return List {
            ForEach(items, id: \.self) { name in
                Button {
                    assistant = name; project = nil; thread = nil; tab = .threads
                } label: {
                    let count = store.threads.filter { $0.assistant == name }.count
                    AssetRow(title: name, subtitle: count.formatted() + (count == 1 ? " thread" : " threads"),
                             icon: "person.crop.circle", disclosure: true)
                }.buttonStyle(.plain).listRowBackground(Foundry.card)
            }
        }.assetList().overlay { emptyState(items.isEmpty, loading: !store.loaded, title: "No assistants") }
    }

    private var projectsView: some View {
        let items = projects.filter { matches($0.title, $0.name, $0.path ?? "") }
            .sorted { $0.title.localizedStandardCompare($1.title) == .orderedAscending }
        return VStack(spacing: 0) {
            if !store.assistants.isEmpty {
                HStack {
                    Menu {
                        ForEach(store.assistants.sorted(), id: \.self) { name in
                            Button(name) { configurationTarget = ConfigurationTarget(id: name) }
                        }
                    } label: {
                        Label("Configure assistant project", systemImage: "slider.horizontal.3")
                    }
                    Spacer()
                }.padding(.horizontal, 18).padding(.vertical, 8)
            }
            List {
                ForEach(items) { item in
                    Button { projectDetail = item } label: {
                        AssetRow(title: item.title, subtitle: item.path, icon: "folder", disclosure: true)
                    }.buttonStyle(.plain).listRowBackground(Foundry.card)
                }
            }.assetList().overlay { emptyState(items.isEmpty && store.directoryError == nil, loading: !store.loaded,
                                               title: store.projects == nil ? "Project directory unavailable" : "No projects") }
        }
    }

    private func projectSheet(_ item: WorkspaceProject) -> some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack { Text(item.title).font(.title2.bold()); Spacer(); Button("Done") { projectDetail = nil } }
            if let path = item.path, !path.isEmpty {
                Text("Root folder").font(.headline)
                Text(path).textSelection(.enabled).foregroundStyle(Foundry.secondary)
            }
            Button("Show threads", systemImage: "bubble.left.and.bubble.right") {
                projectDetail = nil; assistant = nil; project = item.name; thread = nil; tab = .threads
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading).padding(24)
        .background(Foundry.canvas).tint(Foundry.accent)
        #if os(macOS)
        .frame(minWidth: 380)
        #else
        .presentationDetents([.medium, .large])
        #endif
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
                ForEach(Set(store.threads.map(\.project) + projects.map(\.name)).sorted(), id: \.self) {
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
                    Picker("Order", selection: $order) {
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
                if hierarchy {
                    ForEach(Set(items.map(\.assistant)).sorted(), id: \.self) { agent in
                        let byProject = Dictionary(grouping: items.filter { $0.assistant == agent }, by: \.project)
                        ForEach(byProject.keys.sorted(), id: \.self) { name in
                            Section(agent + " · " + projectTitle(name)) {
                                ForEach(ThreadLine.outline(byProject[name] ?? [], collapsed: collapsed)) { line in threadRow(line) }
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
        let stamp = order == .created ? item.created : item.updated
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
                let parts = [hierarchy ? nil : item.assistant + " · " + projectTitle(item.project),
                             stamp.map { Date(timeIntervalSince1970: $0).formatted(date: .abbreviated, time: .shortened) }]
                AssetRow(title: item.name, subtitle: parts.compactMap { $0 }.joined(separator: " · "),
                         icon: item.parent == nil ? "bubble.left" : "arrow.triangle.branch", disclosure: true)
            }.buttonStyle(.plain)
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
