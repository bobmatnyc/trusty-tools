import SwiftUI
import UniformTypeIdentifiers
import QuickLook

struct WorkspaceMedia<Filters: View>: View {
    let api: ChatAPI
    let threads: [ThreadItem]
    let allThreads: [ThreadItem]
    @Binding var thread: ThreadKey?
    let search: String
    let revision: Int
    @ViewBuilder let filters: () -> Filters
    let openCanvas: (WorkspaceFile) -> Void

    private enum Location: String, CaseIterable { case conversations = "Thread files", folders = "Folders" }
    @State private var location = Location.conversations
    @State private var category = FileCategory.all
    @State private var fileOrder = AssetFileOrder.shared
    @State private var currentRoot: WorkspaceRoot?
    @State private var path = ""
    @State private var roots: [WorkspaceRoot] = []
    @State private var files: [WorkspaceFile] = []
    @State private var issue: String?
    @State private var loading = false
    @State private var retry = 0
    @State private var previewURL: URL?
    @State private var previewing: WorkspaceFile?
    @State private var failedPreview: (file: WorkspaceFile, message: String)?

    private struct Query: Equatable {
        let threads: [ThreadKey]
        let location: Location
        let root: WorkspaceRoot?
        let path: String
        let revision: Int
        let retry: Int
    }

    private var query: Query {
        let keys = location == .conversations ? threads.map(\.key).filter { thread == nil || $0 == thread } : []
        return Query(threads: keys, location: location, root: currentRoot, path: path, revision: revision, retry: retry)
    }

    private var visibleFiles: [WorkspaceFile] {
        files.filter { file in
            (search.isEmpty || file.name.localizedStandardContains(search))
                && (file.isDirectory || category == .all || FileCategory(file) == category)
        }.sorted(by: fileOrder.precedes)
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Menu {
                    Picker("Source", selection: $location) {
                        ForEach(Location.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                    }
                } label: { Label(location.rawValue, systemImage: location == .folders ? "folder" : "bubble.left") }
                Spacer()
                if location == .conversations { filters() }
                Menu {
                    Picker("File type", selection: $category) {
                        ForEach(FileCategory.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                    }
                    Picker("Order", selection: $fileOrder) {
                        ForEach(AssetFileOrder.allCases.filter { $0 != .shared || location == .conversations }, id: \.self) { order in
                            Text(order.rawValue).tag(order)
                                .disabled(order != .name && !files.contains { order.date($0) != nil })
                        }
                    }
                } label: { Label(category.rawValue, systemImage: "slider.horizontal.3") }
            }.buttonStyle(.borderless).controlSize(.small).padding(.horizontal, 16).padding(.vertical, 9)
            if let issue { AssetFailure(message: issue) { retry += 1 } }
            if let failedPreview { AssetFailure(message: failedPreview.message) { select(failedPreview.file) } }
            if location == .folders, let root = currentRoot {
                HStack {
                    Button { goUp() } label: { Label("Back", systemImage: "chevron.backward") }
                        .buttonStyle(.borderless)
                    Text(path.isEmpty ? root.name : root.name + " / " + path)
                        .lineLimit(1).truncationMode(.head).font(.caption)
                    Spacer()
                }.padding(.horizontal, 16).padding(.vertical, 5)
            }
            if loading || previewing != nil { ProgressView().controlSize(.small).padding(5) }
            mediaList
        }
        .task(id: query) { await load(query) }
        .task(id: previewing) {
            if let file = previewing { await preview(file) }
        }
        .onChange(of: location) { _, value in
            category = .all
            fileOrder = value == .folders ? .name : .shared
            failedPreview = nil
        }
        .quickLookPreview($previewURL)
        .onChange(of: previewURL) { old, new in
            if let old, old != new { try? FileManager.default.removeItem(at: old.deletingLastPathComponent()) }
        }
        .onDisappear {
            if let previewURL { try? FileManager.default.removeItem(at: previewURL.deletingLastPathComponent()) }
        }
    }

    private var mediaList: some View {
        let browsingRoots = location == .folders && currentRoot == nil
        let matchingRoots = roots.filter { search.isEmpty || $0.name.localizedStandardContains(search) }
        let items = visibleFiles
        let threadNames = Dictionary(allThreads.map { ($0.key, $0.name) }, uniquingKeysWith: { first, _ in first })
        return List {
            if browsingRoots {
                ForEach(matchingRoots) { root in
                    Button { path = ""; currentRoot = root } label: {
                        AssetRow(title: root.name, subtitle: nil, icon: "folder", disclosure: true)
                    }.buttonStyle(.plain).listRowBackground(Foundry.card)
                }
            } else {
                ForEach(items) { file in
                    Button { select(file) } label: {
                        let bytes = file.size.map { ByteCountFormatter.string(fromByteCount: Int64($0), countStyle: .file) }
                        let threadName = file.thread.flatMap { threadNames[$0] }
                        let when = fileOrder.date(file)?.formatted(date: .abbreviated, time: .omitted)
                        let detail = [threadName, file.thread == nil ? nil : file.source, when, bytes].compactMap { $0 }.joined(separator: " · ")
                        AssetRow(title: file.name, subtitle: detail, icon: file.isDirectory ? "folder" : FileCategory(file).icon, disclosure: true)
                    }.buttonStyle(.plain).listRowBackground(Foundry.card)
                }
            }
        }.assetList().overlay {
            if !loading, issue == nil, browsingRoots ? matchingRoots.isEmpty : items.isEmpty {
                ContentUnavailableView(browsingRoots ? "No matching folders" : "No matching files",
                                       systemImage: browsingRoots ? "folder" : "doc")
            }
        }
    }

    private func goUp() {
        if path.isEmpty { currentRoot = nil }
        else { path = path.split(separator: "/").dropLast().joined(separator: "/") }
    }

    private func select(_ file: WorkspaceFile) {
        failedPreview = nil
        if file.isDirectory { path = file.path }
        else if file.source == "Document" && (file.name as NSString).pathExtension.lowercased() == "md" { openCanvas(file) }
        else { previewing = file }
    }

    private func load(_ request: Query) async {
        files.removeAll()
        roots.removeAll()
        issue = nil
        loading = true
        defer { if !Task.isCancelled { loading = false } }
        do {
            if request.location == .folders {
                if let root = request.root {
                    let result = try await api.workspaceFiles(root: root.id, path: request.path)
                    try Task.checkCancellation()
                    files = result
                } else {
                    let result = try await api.workspaceRoots()
                    try Task.checkCancellation()
                    roots = result
                }
            } else {
                await loadThreadFiles(request.threads)
            }
        } catch { if !Task.isCancelled { issue = error.localizedDescription } }
    }

    private func loadThreadFiles(_ keys: [ThreadKey]) async {
        // Limit concurrent history reads while displaying results as they arrive.
        await withTaskGroup(of: ([WorkspaceFile], String?).self) { group in
            let api = self.api
            var next = keys.makeIterator()
            func schedule(_ key: ThreadKey) {
                group.addTask {
                    do { return (try await api.workspaceTurnFiles(key), nil) }
                    catch { return ([], error.localizedDescription) }
                }
            }
            for _ in 0..<min(3, keys.count) {
                if let key = next.next() { schedule(key) }
            }
            var failed = 0
            for await (result, error) in group {
                guard !Task.isCancelled else { group.cancelAll(); return }
                files.append(contentsOf: result)
                if let error {
                    failed += 1
                    issue = "\(failed) conversation" + (failed == 1 ? "" : "s") + " couldn’t load. " + error
                }
                if let key = next.next() { schedule(key) }
            }
        }
    }

    private func preview(_ file: WorkspaceFile) async {
        defer { if !Task.isCancelled { previewing = nil } }
        let folder = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)
        do {
            let data = try await api.workspaceData(file)
            try Task.checkCancellation()
            guard !file.name.isEmpty, file.name != ".", file.name != "..", !file.name.contains("/"),
                  !file.name.contains("\0") else { throw ChatError("This file has an invalid preview name.") }
            let url = folder.appending(path: file.name, directoryHint: .notDirectory)
            try await Task.detached(priority: .userInitiated) {
                try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                       attributes: [.posixPermissions: 0o700])
                try data.write(to: url, options: .atomic)
            }.value
            try Task.checkCancellation()
            previewURL = url
        } catch {
            try? FileManager.default.removeItem(at: folder)
            if !Task.isCancelled { failedPreview = (file, error.localizedDescription) }
        }
    }
}
