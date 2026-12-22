import SwiftUI

struct MediaSharePane: View {
    let store: ChatStore
    let file: WorkspaceFile
    let close: () -> Void
    let refreshed: () -> Void
    let openChat: (ThreadKey) -> Void
    @State private var destination: String?
    @State private var channelMode = false
    @State private var channels: AssistantResourcesResponse?
    @State private var selected: ResourceEntry?
    @State private var issue: String?
    @State private var viewerID = UUID()
    @State private var working = false
    @State private var receipt: String?
    @State private var requestID = UUID()
    private var agent: String? { destination ?? file.thread?.assistant ?? store.activeAssistant }

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: "Share media", subtitle: file.name, close: close) { EmptyView() }
            Divider()
            Form {
                if let receipt {
                    Label(receipt, systemImage: "checkmark.circle")
                } else if let agent {
                    Section {
                        Picker("Assistant", selection: Binding(get: { agent }, set: { destination = $0 })) {
                            ForEach(store.assistants.sorted(), id: \.self) { Text($0).tag($0) }
                        }
                        Picker("Destination", selection: $channelMode) {
                            Text("Internal").tag(false)
                            Text("Registered channel").tag(true)
                        }.pickerStyle(.segmented)
                    }
                    if let issue { Text(issue).foregroundStyle(Foundry.secondary) }
                    if channelMode {
                        Section("Send from " + agent) {
                            if let channels, channels.instance == agent {
                                let targets = channels.entries.filter { $0.enabled == true && $0.send_enabled == true }
                                if targets.isEmpty { Text("No registered channels allow sending.") }
                                ForEach(targets) { channel in
                                    Button { selected = channel; requestID = UUID() } label: {
                                        AssetRow(title: channel.title, subtitle: channel.detail, icon: "paperplane", disclosure: true)
                                    }.buttonStyle(.plain)
                                }
                                if let selected, targets.contains(where: { $0.id == selected.id }) {
                                    Text("Send “\(file.name)” to \(selected.title) via \(agent)?")
                                    Button("Send file") { send(agent, selected, channels.revision) }
                                }
                            } else if issue == nil { ProgressView() }
                        }
                    } else {
                        Section("Media viewer") {
                            Text("Share a copy with " + agent + " without starting a conversation.")
                            Button("Share with " + agent) { shareInternally(agent) }
                        }
                        Section("Attach to a draft in " + agent) {
                            let rows = store.threads.filter { $0.assistant == agent }.sorted(by: ThreadOrder.modified.precedes)
                            if rows.isEmpty { Text("Create a conversation with this assistant first.") }
                            ForEach(rows, id: \.key) { row in
                                Button { attach(row.key) } label: {
                                    AssetRow(title: row.name, subtitle: row.project, icon: "paperclip", disclosure: true)
                                }.buttonStyle(.plain).disabled(store.busy.contains(row.key))
                            }
                        }
                    }
                }
            }.formStyle(.grouped).scrollContentBackground(.hidden)
            if working { ProgressView().padding() }
        }.disabled(working)
        .onChange(of: agent) { _, _ in viewerID = UUID(); issue = nil }
        .task(id: channelMode ? agent : nil) {
            channels = nil; issue = nil; selected = nil
            guard channelMode, let agent else { return }
            do {
                let snapshot = try await store.api.resources(agent, .channels)
                try Task.checkCancellation()
                channels = snapshot
            } catch { if !Task.isCancelled { issue = error.localizedDescription } }
        }
    }

    private func shareInternally(_ name: String) {
        guard !working else { return }
        working = true
        Task {
            defer { working = false }
            do {
                try await store.api.shareInViewer(file, with: name, requestID: viewerID)
                receipt = "Shared with " + name + " in Media."
                refreshed()
            } catch { issue = error.localizedDescription }
        }
    }

    private func attach(_ key: ThreadKey) {
        guard !working else { return }
        working = true
        Task {
            defer { working = false }
            do {
                if let size = file.size, size > DraftAttachment.maxBytes {
                    throw ChatError("This file exceeds the 5 MB chat attachment limit.")
                }
                let data = try await store.api.workspaceData(file)
                guard store.threads.contains(where: { $0.key == key }), !store.busy.contains(key) else {
                    throw ChatError("Choose an available thread.")
                }
                let attachment = DraftAttachment(name: file.name, data: data)
                store.addAttachments([attachment], to: key)
                guard store.attachments[key]?.last?.id == attachment.id else {
                    throw ChatError(store.errors[key] ?? "Couldn’t attach the file.")
                }
                openChat(key)
            } catch { issue = error.localizedDescription }
        }
    }

    private func send(_ name: String, _ channel: ResourceEntry, _ revision: String) {
        guard !working else { return }
        working = true
        Task {
            defer { working = false }
            do {
                try await store.api.sendMedia(file, from: name, channel: channel, revision: revision, requestID: requestID)
                receipt = "Sent to " + channel.title
            } catch { issue = error.localizedDescription }
        }
    }
}

extension ChatAPI {
    func sendMedia(_ file: WorkspaceFile, from name: String, channel: ResourceEntry,
                   revision: String, requestID: UUID) async throws {
        struct Delivery: Decodable {
            let instance: String
            let channel: String
            let request_id: String
            let status: String
            let receipt: String
        }
        guard channel.enabled == true, channel.send_enabled == true, !channel.id.isEmpty,
              !file.isDirectory, !revision.isEmpty else { throw ChatError("Refresh the channel list.") }
        var body = ["channel":channel.id, "revision":revision, "request_id":requestID.uuidString, "name":file.name]
        body.merge(try mediaSource(file)) { current, _ in current }
        let delivery: Delivery = try await configuration([scope(name), "media", "share"], method: "POST", body: body)
        guard delivery.instance == name, delivery.channel == channel.id, delivery.request_id == requestID.uuidString,
              delivery.status == "sent", !delivery.receipt.isEmpty else { throw ChatError("Delivery wasn’t confirmed. Check the channel before retrying.") }
    }

    private func mediaSource(_ file: WorkspaceFile) throws -> [String: String] {
        guard !file.isDirectory, !file.name.isEmpty else { throw ChatError("Choose a file to share.") }
        var body = ["name": file.name]
        if let thread = file.thread {
            guard !thread.thread.isEmpty else { throw ChatError("Choose a conversation file.") }
            body["source_assistant"] = try scope(thread.assistant)
            body["thread"] = thread.thread
            guard let turn = file.turnID, !turn.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw ChatError("Reload Media to identify the original message.")
            }
            body["turn"] = turn
            if file.source != "Produced file" {
                guard let attachment = file.attachmentID, !attachment.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                    throw ChatError("Reload Media to identify the attachment.")
                }
                body["attachment"] = attachment
            }
        } else {
            guard !file.root.isEmpty, !file.path.isEmpty else { throw ChatError("Choose a workspace file.") }
            body["root"] = file.root
            body["path"] = file.path
        }
        return body
    }

    // A viewer share must be discoverable through the existing signed Media listing.
    func shareInViewer(_ file: WorkspaceFile, with name: String, requestID: UUID) async throws {
        struct Copy: Decodable {
            let instance: String
            let request_id: String
            let thread: String
            let attachment: String
        }
        var body = try mediaSource(file)
        body["destination"] = "viewer"
        body["request_id"] = requestID.uuidString
        let copy: Copy = try await configuration([scope(name), "media", "share"], method: "POST", body: body)
        guard copy.instance == name, copy.request_id == requestID.uuidString,
              copy.thread.range(of: #"^thr_[0-9a-f]{16}$"#, options: .regularExpression) != nil,
              !copy.attachment.isEmpty else { throw ChatError("Couldn’t verify the shared file.") }
        let files = try await workspaceTurnFiles(ThreadKey(assistant: name, thread: copy.thread))
        guard files.contains(where: { $0.attachmentID == copy.attachment && $0.name == file.name }) else {
            throw ChatError("The copy hasn’t appeared in Media yet. Refresh to check.")
        }
    }
}
