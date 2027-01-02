import SwiftUI

struct MediaSharePane: View {
    let store: ChatStore
    let file: WorkspaceFile
    let close: () -> Void
    let openChat: (ThreadKey) -> Void
    @State private var destination: String?
    @State private var issue: String?
    @State private var working = false
    private var agent: String? { destination ?? file.thread?.assistant ?? store.activeAssistant }

    var body: some View {
        VStack(spacing: 0) {
            WorkspaceHeader(title: "Share media", subtitle: file.name, close: close) { EmptyView() }
            Divider()
            Form {
                if let agent {
                    Picker("Assistant", selection: Binding(get: { agent }, set: { destination = $0 })) {
                        ForEach(store.assistants.sorted(), id: \.self) { Text(AssistantName.display($0)).tag($0) } // #14907: shown capitalized; the tag stays the id.
                    }
                    LabeledContent("Media viewer sharing", value: "Not available")
                    LabeledContent("Registered channels", value: "Not available")
                    if let issue { Text(issue).foregroundStyle(Foundry.secondary) }
                    Section("Attach to a draft in " + AssistantName.display(agent)) { // #14907
                        let rows = store.threads.filter { $0.assistant == agent }.sorted(by: ThreadOrder.modified.precedes)
                        if rows.isEmpty { Text("Create a conversation with this assistant first.") }
                        ForEach(rows, id: \.key) { row in
                            Button { attach(row.key) } label: {
                                AssetRow(title: row.name, subtitle: row.project, icon: "paperclip", disclosure: true)
                            }.buttonStyle(.plain).disabled(store.busy.contains(row.key))
                        }
                    }
                }
            }.formStyle(.grouped).scrollContentBackground(.hidden)
            if working { ProgressView().padding() }
        }.disabled(working)
        .onChange(of: agent) { _, _ in issue = nil }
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
                let attachment = try await AttachmentWork.shared.prepare { [name = file.name] in RawAttachment(name: name, data: data) }
                store.addAttachments([attachment], to: key)
                guard store.attachments[key]?.last?.id == attachment.id else {
                    throw ChatError(store.errors[key] ?? "Couldn’t attach the file.")
                }
                openChat(key)
            } catch { issue = AttachmentProblem.text(for: error) }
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
