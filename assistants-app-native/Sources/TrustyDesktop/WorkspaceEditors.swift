import SwiftUI

/// Why: Settings > Assistant > Channels had no way out (see #14909). The page replaces the
/// sidebar and its "Back to chat", ⌘, was off outside the chat, Escape did nothing, and a plain
/// button takes clicks only on its glyph, so the Back target was the 8-point chevron alone.
/// What: Back takes clicks on its whole 32 by 36 frame, and Escape presses it. A layer that
/// covers a header disables it (`.disabled`), so exactly one Escape is live.
/// Test: `SettingsTrapTests.testChannelsPageBackTakesItsWholeFrame`,
/// `SettingsTrapTests.testEscapeLeavesTheChannelsPage`.
struct WorkspaceHeader<Actions: View>: View {
    let title: String
    var subtitle: String? = nil
    let close: () -> Void
    @ViewBuilder let actions: () -> Actions

    var body: some View {
        HStack(spacing: 10) {
            Button(action: close) {
                Image(systemName: "chevron.left").frame(width: 32, height: 36).contentShape(Rectangle())
            }
                .buttonStyle(.plain).accessibilityLabel("Back").help("Back (Esc)")
                .keyboardShortcut(.cancelAction)
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.headline).lineLimit(1)
                if let subtitle, !subtitle.isEmpty {
                    Text(subtitle).font(.caption).foregroundStyle(Foundry.secondary)
                        .lineLimit(1).truncationMode(.middle)
                }
            }
            Spacer(minLength: 4)
            actions()
        }
        .padding(.horizontal, 14).padding(.vertical, 8)
        .background(Foundry.canvas)
    }
}

struct WorkspaceCanvas: View {
    let file: WorkspaceFile
    let store: ChatStore
    let close: () -> Void

    var body: some View {
        CanvasDocument(file: file, store: store, close: close).id(file)
    }
}

private struct CanvasDraft: Codable {
    let fileHash: String
    let index: Int?
    let blockHash: String?
    let text: String
    let uncertainAppend: Bool
}

private struct CanvasDocument: View {
    let file: WorkspaceFile
    let store: ChatStore
    let close: () -> Void
    @State private var document: WorkspaceDocument?
    @State private var draftBase: CanvasDraft?
    @State private var draftWarning: String?
    @State private var editedBlock: WorkspaceBlock?
    @State private var editing = false
    @State private var draft = ""
    @State private var loading = true
    @State private var saving = false
    @State private var problem: String?
    @State private var conflict: WorkspaceDocument?
    @State private var attemptedAppend: String?
    @State private var pendingNavigation: CanvasNavigation?
    @FocusState private var focused: Bool

    private enum CanvasNavigation { case close, read }
    private var dirty: Bool { editing && draft != (editedBlock?.text ?? "") }
    private var title: String { file.name.isEmpty ? file.path : file.name }

    private var scope: String {
        [store.selection?.assistant ?? "", store.selection?.thread ?? "", file.root, file.path].joined(separator: "\0")
    }

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: title, subtitle: file.path) {
                navigate(.close)
            } actions: {
                if editing {
                    Button("Cancel") { navigate(.read) }.disabled(saving)
                    Button("Save") { Task { await save() } }
                        .buttonStyle(.borderedProminent).keyboardShortcut("s", modifiers: .command)
                        .disabled(!dirty || saving || conflict != nil || attemptedAppend != nil)
                } else if document != nil {
                    Button { edit(nil) } label: { Label("Add section", systemImage: "plus") }
                        .labelStyle(.iconOnly).help("Add section")
                }
            }
            Divider()
            if loading {
                Spacer()
                ProgressView("Opening document…")
                Spacer()
            } else if document == nil {
                Spacer()
                ContentUnavailableView {
                    Label("Couldn’t open document", systemImage: "doc.text")
                } description: {
                    Text(problem ?? "The document is unavailable.")
                } actions: {
                    Button("Try again") { Task { await load() } }
                }
                Spacer()
            } else if editing {
                editor
            } else if let document {
                reader(document)
            }
        }
        .background(Foundry.canvas).foregroundStyle(Foundry.text).tint(Foundry.accent)
        .task { await load() }
        .workspaceDecision("Discard your unsaved edit?", active: pendingNavigation != nil) {
            if let next = pendingNavigation {
                if next == .close, store.cache != nil {
                    Button("Keep draft and close") { pendingNavigation = nil; Task { await saveDraftAndClose() } }
                }
                Button("Discard edit", role: .destructive) { transition(next) }
                Button("Keep editing") { pendingNavigation = nil }
            }
        }
    }

    private func reader(_ document: WorkspaceDocument) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if document.blocks.isEmpty {
                    ContentUnavailableView {
                        Label("Empty document", systemImage: "doc")
                    } actions: { Button("Write the first section") { edit(nil) } }
                }
                ForEach(document.blocks, id: \.index) { block in
                    if block.kind == "frontmatter" || block.kind == "front_matter" {
                        DisclosureGroup("Document metadata") {
                            Text(verbatim: block.text).font(.system(.caption, design: .monospaced))
                                .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                        }.foregroundStyle(Foundry.secondary)
                    } else {
                        HStack(alignment: .top, spacing: 8) {
                            blockContent(block).frame(maxWidth: .infinity, alignment: .leading)
                            Button { edit(block) } label: {
                                Image(systemName: "pencil").padding(5)
                            }
                            .buttonStyle(.plain).foregroundStyle(Foundry.secondary)
                            .accessibilityLabel("Edit " + sectionTitle(block))
                            .help("Edit Markdown source")
                        }
                    }
                }
            }
            .frame(maxWidth: 780, alignment: .leading).padding(22)
            .frame(maxWidth: .infinity)
        }
    }

    @ViewBuilder private func blockContent(_ block: WorkspaceBlock) -> some View {
        switch block.kind {
        case "heading":
            Text(verbatim: sectionTitle(block)).font(.title3.weight(.semibold)).textSelection(.enabled)
        case "code", "fence", "table":
            ScrollView(.horizontal) {
                Text(verbatim: block.text).font(.system(.callout, design: .monospaced))
                    .textSelection(.enabled).padding(10)
            }.background(Foundry.raised, in: .rect(cornerRadius: 8))
        default:
            let rendered = try? AttributedString(markdown: block.text,
                options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))
            Text(rendered ?? AttributedString(block.text)).font(.body).lineSpacing(4).textSelection(.enabled)
        }
    }

    private func sectionTitle(_ block: WorkspaceBlock) -> String {
        let first = block.text.split(whereSeparator: \.isNewline).first.map(String.init) ?? ""
        let label = first.drop(while: { $0 == "#" || $0.isWhitespace })
        return label.isEmpty ? "section" : String(label.prefix(68))
    }

    private var editor: some View {
        VStack(alignment: .leading, spacing: 12) {
            Label(editedBlock.map(sectionTitle) ?? "New section", systemImage: "text.alignleft")
                .font(.subheadline.weight(.medium)).lineLimit(1)
            if let conflict {
                VStack(alignment: .leading, spacing: 8) {
                    Text("This section changed on the Mac. Your edit is still here.").font(.callout)
                    if let index = editedBlock?.index,
                       let latest = conflict.blocks.first(where: { $0.index == index }) {
                        DisclosureGroup("Current source on the Mac") {
                            ScrollView { Text(verbatim: latest.text).textSelection(.enabled).font(.system(.caption, design: .monospaced)) }
                                .frame(maxHeight: 110)
                        }
                    }
                    HStack {
                        Button("Copy my edit") { copyDraft() }
                        Button("Use current document") { pendingNavigation = .read }
                    }
                }
                .padding(12).frame(maxWidth: .infinity, alignment: .leading)
                .background(Foundry.raised, in: .rect(cornerRadius: 10))
            } else if attemptedAppend != nil {
                VStack(alignment: .leading, spacing: 8) {
                    Text("The Mac may have received this section. Check its saved copy before trying again.")
                    Button("Check saved document") { Task { await checkAppend() } }.disabled(saving)
                    Button("Copy my edit") { copyDraft() }
                }.font(.callout)
            }
            if let problem { Text(problem).font(.callout).foregroundStyle(.red).textSelection(.enabled) }
            if let draftWarning { Text(draftWarning).font(.caption).foregroundStyle(.red) }
            TextEditor(text: Binding(get: { draft }, set: { newValue in
                draft = newValue
                persist()
            }))
                .font(.system(.body, design: .monospaced))
                .scrollContentBackground(.hidden).padding(10)
                .background(Foundry.card, in: .rect(cornerRadius: 10))
                .overlay { RoundedRectangle(cornerRadius: 10).stroke(Foundry.border) }
                .focused($focused).disabled(saving)
                .accessibilityLabel("Markdown source")
            if saving { ProgressView("Saving…").controlSize(.small) }
        }
        .frame(maxWidth: 800, maxHeight: .infinity).padding(16)
        .frame(maxWidth: .infinity)
    }

    private func edit(_ block: WorkspaceBlock?) {
        editedBlock = block
        draftBase = document.map { CanvasDraft(fileHash: $0.fileHash, index: block?.index, blockHash: block?.hash, text: "", uncertainAppend: false) }
        draft = block?.text ?? ""
        conflict = nil
        attemptedAppend = nil
        problem = nil
        editing = true
        focused = true
    }

    private func load() async {
        loading = true
        problem = nil
        defer { loading = false }
        do {
            let current = try await store.api.workspaceDocument(file)
            try Task.checkCancellation()
            document = current
            guard let data = try await store.cache?.readWorkspaceDraft(scope) else { return }
            let saved = try JSONDecoder().decode(CanvasDraft.self, from: data)
            try Task.checkCancellation()
            draftBase = saved
            editedBlock = saved.index.flatMap { index in current.blocks.first { $0.index == index } }
            draft = saved.text
            editing = true
            if saved.uncertainAppend {
                attemptedAppend = saved.fileHash
            } else if saved.index != nil && (editedBlock == nil || editedBlock?.hash != saved.blockHash) {
                conflict = current
            }
        } catch { if !Task.isCancelled { problem = error.localizedDescription } }
    }

    private func save() async {
        guard dirty, !saving, conflict == nil, attemptedAppend == nil, let document else { return }
        saving = true
        problem = nil
        defer { saving = false }
        do {
            if let block = editedBlock {
                self.document = try await store.api.workspaceSave(document, block: block, text: draft)
            } else {
                self.document = try await store.api.workspaceAppend(document, text: draft)
            }
            transition(.read)
        } catch let stale as WorkspaceConflict {
            conflict = stale.latest
            problem = stale.localizedDescription
        } catch {
            if editedBlock == nil { attemptedAppend = document.fileHash; persist() }
            problem = error.localizedDescription
        }
    }

    private func checkAppend() async {
        guard let oldHash = attemptedAppend, !saving else { return }
        saving = true
        defer { saving = false }
        do {
            let latest = try await store.api.workspaceDocument(file)
            attemptedAppend = nil
            problem = nil
            if oldHash == latest.fileHash { document = latest }
            else { conflict = latest }
        } catch { problem = error.localizedDescription }
    }

    private func draftData(clear: Bool) throws -> Data? {
        guard !clear, let base = draftBase else { return nil }
        let record = CanvasDraft(fileHash: base.fileHash, index: base.index, blockHash: base.blockHash,
                                 text: draft, uncertainAppend: attemptedAppend != nil)
        return try JSONEncoder().encode(record)
    }

    private func persist(clear: Bool = false) {
        guard let cache = store.cache, draftBase != nil else { return }
        let token = DispatchTime.now().uptimeNanoseconds
        let scope = scope
        do {
            let data = try draftData(clear: clear)
            Task {
                do { try await cache.writeWorkspaceDraft(data, scope: scope, revision: token) }
                catch { draftWarning = "Couldn’t protect the draft on this device. Keep the editor open or copy your edit." }
            }
        } catch { draftWarning = "Couldn’t encode the draft on this device." }
    }

    private func saveDraftAndClose() async {
        guard !saving, let cache = store.cache else { return }
        saving = true
        defer { saving = false }
        do {
            try await cache.writeWorkspaceDraft(try draftData(clear: false), scope: scope, revision: DispatchTime.now().uptimeNanoseconds)
            close()
        } catch { draftWarning = "Couldn’t save this draft on your device. Keep the editor open or copy your edit." }
    }

    private func copyDraft() {
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(draft, forType: .string)
        #else
        UIPasteboard.general.string = draft
        #endif
    }

    private func navigate(_ next: CanvasNavigation) {
        guard !saving else { return }
        if dirty { pendingNavigation = next }
        else { transition(next) }
    }

    private func transition(_ next: CanvasNavigation) {
        pendingNavigation = nil
        if editing { persist(clear: true) }
        focused = false
        if let conflict { document = conflict }
        conflict = nil
        attemptedAppend = nil
        problem = nil
        draft = ""
        editedBlock = nil
        draftBase = nil
        editing = false
        if next == .close { close() }
    }
}
