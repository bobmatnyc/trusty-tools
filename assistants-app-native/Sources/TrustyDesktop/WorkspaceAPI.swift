import Foundation

struct WorkspaceRoot: Decodable, Identifiable, Hashable {
    let id: String
    let name: String
}

struct WorkspaceProject: Codable, Identifiable, Hashable {
    let name: String
    let title: String
    let path: String?
    var id: String { name }
}

struct ProducedFile: Decodable {
    let name: String
    let size: Int
    let kind: String
}

struct WorkspaceFile: Identifiable, Hashable {
    let root: String
    let path: String
    let name: String
    let isDirectory: Bool
    let size: Int?
    var source = "Document"
    var createdAt: Date?
    var modifiedAt: Date?
    var submittedAt: Date?
    var thread: ThreadKey?
    var turnID: String?
    var attachmentID: String?
    var id: [String] { [source, root, path, thread?.assistant ?? "", thread?.thread ?? "", turnID ?? "", attachmentID ?? ""] }
}

struct WorkspaceBlock: Decodable, Identifiable, Hashable {
    let index: Int
    let kind: String
    let hash: String
    let text: String
    var id: Int { index }
}

struct WorkspaceDocument: Decodable {
    let root: String
    let path: String
    let name: String
    let fileHash: String
    let blocks: [WorkspaceBlock]

    enum CodingKeys: String, CodingKey {
        case root, path, name, blocks
        case fileHash = "file_hash"
    }
}

struct WorkspaceConflict: LocalizedError {
    let latest: WorkspaceDocument
    var errorDescription: String? { "This block changed on disk. Review the current version before saving." }
}

extension ChatAPI {
    private func workspaceRequest(_ operation: String, _ fields: [String: Any]) async throws -> Data {
        var request = URLRequest(url: session.base.appending(path: "workspace/\(operation)"),
                                 cachePolicy: .reloadIgnoringLocalCacheData)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: fields)
        let (data, response) = try await session.transport.data(for: session.signed(request))
        let status = (response as? HTTPURLResponse)?.statusCode
        if status == 409 {
            struct Conflict: Decodable { let doc: WorkspaceDocument }
            if let conflict = try? JSONDecoder().decode(Conflict.self, from: data) {
                throw WorkspaceConflict(latest: conflict.doc)
            }
        }
        if status == 403, (response as? HTTPURLResponse)?.value(forHTTPHeaderField: "X-TA-Workspace") == "disabled" {
            throw ChatError("On your Mac, open Paired Devices and allow workspace access for this iPhone.")
        }
        guard status == 200 || status == 201 else {
            struct Issue: Decodable { let error: String }
            throw ChatError((try? JSONDecoder().decode(Issue.self, from: data))?.error ?? "Workspace request failed (\(status ?? 0)).")
        }
        return data
    }

    func workspaceRoots() async throws -> [WorkspaceRoot] {
        struct Roots: Decodable { let roots: [WorkspaceRoot] }
        return try JSONDecoder().decode(Roots.self, from: await workspaceRequest("roots", [:])).roots
    }

    func workspaceFiles(root: String, path: String) async throws -> [WorkspaceFile] {
        struct Item: Decodable { let name: String; let dir: Bool; let size: Int?; let created: Double?; let modified: Double? }
        struct Listing: Decodable { let root: String; let path: String; let entries: [Item] }
        let data = try await workspaceRequest("files", ["root": root, "path": path, "dates": true])
        let directory = try JSONDecoder().decode(Listing.self, from: data)
        guard directory.root == root, directory.path == path else { throw ChatError("Unexpected workspace folder.") }
        return directory.entries.map { item in
            WorkspaceFile(root: root, path: path.isEmpty ? item.name : path + "/" + item.name,
                          name: item.name, isDirectory: item.dir, size: item.size,
                          createdAt: item.created.map { Date(timeIntervalSince1970: $0) },
                          modifiedAt: item.modified.map { Date(timeIntervalSince1970: $0) })
        }
    }

    func workspaceTurnFiles(_ key: ThreadKey) async throws -> [WorkspaceFile] {
        let saved = try await history(key)
        return saved.turns.flatMap { turn in
            let at = turn.at.map { Date(timeIntervalSince1970: $0) }
            let uploads = (turn.attachments ?? []).map { item in
                WorkspaceFile(root: "", path: item.name, name: item.name, isDirectory: false, size: item.size,
                              source: "Attachment", submittedAt: at, thread: key, turnID: turn.turn_id, attachmentID: item.id)
            }
            return uploads + (turn.files ?? []).map { item in
                WorkspaceFile(root: "", path: item.name, name: item.name, isDirectory: false, size: item.size,
                              source: "Produced file", submittedAt: at, thread: key, turnID: turn.turn_id)
            }
        }
    }

    func workspaceData(_ file: WorkspaceFile) async throws -> Data {
        if let thread = file.thread {
            if let attachment = file.attachmentID {
                return try await workspaceRequest("attachment", ["assistant": thread.assistant, "id": attachment])
            }
            return try await workspaceRequest("produced", ["assistant": thread.assistant, "thread": thread.thread, "name": file.name])
        }
        return try await workspaceRequest("read", ["root": file.root, "path": file.path])
    }

    func workspaceDocument(_ file: WorkspaceFile) async throws -> WorkspaceDocument {
        guard file.thread == nil else { throw ChatError("Conversation files are read-only.") }
        return try JSONDecoder().decode(WorkspaceDocument.self, from: await workspaceRequest("document", ["root": file.root, "path": file.path]))
    }

    func workspaceSave(_ doc: WorkspaceDocument, block: WorkspaceBlock, text: String) async throws -> WorkspaceDocument {
        let data = try await workspaceRequest("save", ["root": doc.root, "path": doc.path, "file_hash": doc.fileHash,
                                                        "block_hash": block.hash, "index": block.index, "text": text])
        return try JSONDecoder().decode(WorkspaceDocument.self, from: data)
    }

    func workspaceAppend(_ doc: WorkspaceDocument, text: String) async throws -> WorkspaceDocument {
        let data = try await workspaceRequest("append", ["root": doc.root, "path": doc.path, "file_hash": doc.fileHash, "text": text])
        return try JSONDecoder().decode(WorkspaceDocument.self, from: data)
    }
}

struct TAProfile: Decodable, Equatable {
    var revision: String? = nil
    let name: String
    let email: String?
    let timezone: String?
    let location: String?
    let preferred_model: String?
    let created_at: String

    enum Field: String, CaseIterable {
        case name, email, timezone, location, preferred_model
        var title: String {
            switch self {
            case .name: "Name"
            case .email: "Email"
            case .timezone: "Time zone"
            case .location: "Location"
            case .preferred_model: "Preferred model"
            }
        }
    }

    var fields: [Field: String] {
        [.name: name, .email: email ?? "", .timezone: timezone ?? "",
         .location: location ?? "", .preferred_model: preferred_model ?? ""]
    }

    func patch(_ fields: [Field: String]) throws -> [String: String] {
        var changes: [String: String] = [:]
        let stored = self.fields
        for (field, value) in fields where stored[field] != value {
            let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else { throw ChatError("The service cannot clear \(field.title.lowercased()).") }
            changes[field.rawValue] = trimmed
        }
        guard !changes.isEmpty else { throw ChatError("There are no changes to save.") }
        return changes
    }
}

struct TAProjectRoot: Decodable {
    var revision: String? = nil
    let instance: String
    let project_dir: String?
    let state: String
    let claimed_by: String?
}

struct TAProjectIndexes: Decodable {
    struct Index: Decodable {
        let index_id: String
        let root_path: String
        let state: String
        let pinned: Bool
        let chunk_count: Int?
    }
    let instance: String
    let project_dir: String?
    let indexes: [Index]
}

struct TAProjectSkills: Decodable {
    struct Skill: Decodable {
        let name: String
        let description: String?
        let source: String
        let path: String
    }
    let instance: String
    let project_dir: String?
    let skills: [Skill]
}

struct TASignIns: Decodable {
    struct Account: Decodable {
        let provider: String
        let identity: String
        let state: String
        let cause: String?
    }
    let instance: String
    let accounts: [Account]
}

extension ChatAPI {
    #if os(macOS)
    /// The local console's own origin, which it wants on every change.
    func consoleOrigin() async throws -> String {
        let directory = try await agents()
        guard let backend = directory.backend, backend.hasPrefix("console "),
              let origin = URLComponents(string: String(backend.dropFirst("console ".count))),
              origin.scheme == "http", ["localhost", "127.0.0.1"].contains(origin.host),
              origin.path.isEmpty, origin.user == nil, origin.password == nil,
              origin.fragment == nil, origin.query == nil, let value = origin.string else {
            throw ChatError("The service has not advertised a local console for configuration changes.")
        }
        return value
    }
    #endif

    func configuration<T: Decodable>(_ suffix: [String], method: String = "GET",
                                              body: [String: String]? = nil) async throws -> T {
        let url = (["console", "assistants"] + suffix).reduce(session.base) { $0.appendingPathComponent($1) }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData)
        request.httpMethod = method
        if let body {
            #if os(macOS)
            request.setValue(try await consoleOrigin(), forHTTPHeaderField: "Origin")
            #endif
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONEncoder().encode(body)
        }
        let (data, response) = try await session.transport.data(for: session.signed(request))
        guard let http = response as? HTTPURLResponse else { throw ChatError("The service did not respond.") }
        guard http.statusCode == 200 else {
            if let message = Self.settingsIssue(suffix, status: http.statusCode, data: data) {
                throw ChatError(message)
            }
            let fallback = switch http.statusCode {
            case 400: "This service couldn’t open the setting. Check that configuration is supported."
            case 403: "This session does not have permission for this setting."
            case 404: "This service does not provide the requested configuration."
            case 409: "This setting changed or conflicts with another project. Reload and review it."
            case 429: "The service is busy. Try again shortly."
            case 503: "The configuration service is unavailable."
            default: "Configuration request failed (\(http.statusCode))."
            }
            throw ChatError((try? JSONDecoder().decode(ChatAPI.Event.self, from: data).error) ?? fallback)
        }
        return try JSONDecoder().decode(T.self, from: data)
    }

    static func settingsIssue(_ path: [String], status: Int, data: Data) -> String? {
        struct Failure: Decodable { let kind: String? }
        let kind = (try? JSONDecoder().decode(Failure.self, from: data))?.kind
        let missingRoute = status == 400 && String(decoding: data, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines) == "reserved service key"
        if missingRoute {
            switch path.last {
            case "profile": return "Your profile is unavailable until the Trusty service is updated."
            case "sign-ins": return "Trusty needs a service update to check linked accounts for " + (path.first.map(AssistantName.display) ?? "this assistant") + "." // #14907
            default: return "This setting needs a Trusty service update."
            }
        }
        if kind == "stale_revision" { return "These settings changed. Reload them before saving." }
        // #14672: the memory browser names each console failure kind.
        if path.count > 1, path[1] == "memory" { return memoryIssue(kind: kind, status: status) }
        guard path.last == "profile" || path.last == "sign-ins" else { return nil }
        if kind == "not_found" {
            return path.last == "profile" ? "Your Trusty profile hasn’t been set up yet." : "Trusty couldn’t find the selected assistant’s account settings."
        }
        if status == 403 { return "This session doesn’t have access to these settings." }
        if status == 404 { return "These settings aren’t available on this service." }
        if status >= 500 {
            return path.last == "profile" ? "Your profile is temporarily unavailable. Try again shortly." : "Trusty couldn’t check linked accounts. Try again shortly."
        }
        return nil
    }

    func readProfile() async throws -> TAProfile {
        try await configuration(["settings", "profile"])
    }

    func saveProfile(_ original: TAProfile, fields: [TAProfile.Field: String]) async throws -> TAProfile {
        var patch = try original.patch(fields)
        // PATCH only the fields being changed. Catch concurrent edits already visible before saving.
        let current = try await readProfile()
        for field in TAProfile.Field.allCases where patch[field.rawValue] != nil {
            guard current.fields[field] == original.fields[field] else {
                throw ChatError("\(field.title) has changed. Reload the profile before saving.")
            }
        }
        guard let revision = original.revision, !revision.isEmpty else {
            throw ChatError("Your service needs an update before you can save profile changes.")
        }
        guard current.revision == revision else { throw ChatError("Your profile has changed. Reload before saving.") }
        patch["revision"] = revision
        let saved: TAProfile = try await configuration(["settings", "profile"], method: "PATCH", body: patch)
        guard saved.revision?.isEmpty == false else { throw ChatError("Reload to check your profile changes.") }
        return saved
    }

    func scope(_ assistant: String) throws -> String {
        let pattern = #"^[A-Za-z0-9_-]{1,64}$"#
        guard assistant != "settings", assistant.range(of: pattern, options: .regularExpression) != nil
        else { throw ChatError("Invalid assistant identifier.") }
        return assistant
    }

    private func verify(_ instance: String, _ assistant: String) throws {
        guard instance == assistant else { throw ChatError("The service returned a different assistant.") }
    }

    func projectRoot(_ assistant: String) async throws -> TAProjectRoot {
        let root: TAProjectRoot = try await configuration([scope(assistant), "project"])
        try verify(root.instance, assistant)
        return root
    }

    func setProjectRoot(_ original: TAProjectRoot, path: String) async throws -> TAProjectRoot {
        guard path.hasPrefix("/"), !path.contains("\0") else { throw ChatError("Enter an absolute folder path on the service host.") }
        let current = try await projectRoot(original.instance)
        guard original.project_dir == current.project_dir else { throw ChatError("The root folder has changed. Reload before saving.") }
        guard let revision = original.revision, !revision.isEmpty, current.revision == revision else {
            throw ChatError("Reload the project before saving the root folder.")
        }
        let root: TAProjectRoot = try await configuration([scope(original.instance), "project"], method: "PUT",
                                                         body: ["project_dir": path, "revision": revision])
        guard root.revision?.isEmpty == false else { throw ChatError("Reload to check the root folder.") }
        try verify(root.instance, original.instance)
        return root
    }

    func projectIndexes(_ assistant: String) async throws -> TAProjectIndexes {
        let response: TAProjectIndexes = try await configuration([scope(assistant), "search-indexes"])
        try verify(response.instance, assistant)
        return response
    }

    func projectSkills(_ assistant: String) async throws -> TAProjectSkills {
        let response: TAProjectSkills = try await configuration([scope(assistant), "skills"])
        try verify(response.instance, assistant)
        return response
    }

    func signIns(_ assistant: String) async throws -> TASignIns {
        let response: TASignIns = try await configuration([scope(assistant), "sign-ins"])
        try verify(response.instance, assistant)
        return response
    }
}
