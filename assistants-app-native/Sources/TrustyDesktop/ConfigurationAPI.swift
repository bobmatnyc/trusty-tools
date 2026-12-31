import Foundation

struct ResourceEntry: Decodable, Identifiable, Sendable {
    let id: String
    let title: String
    let detail: String?
    let granted: Bool?
    let send_enabled: Bool?
    let enabled: Bool?
}

struct AssistantResourcesResponse: Decodable {
    let instance: String
    let revision: String
    let entries: [ResourceEntry]

    func checked(_ assistant: String) throws -> Self {
        guard instance == assistant, Set(entries.map(\.id)).count == entries.count,
              entries.allSatisfy({ !$0.id.isEmpty }) else { throw ChatError("Unexpected assistant resources.") }
        return self
    }
}

struct InstructionText: Decodable {
    let instance: String
    let revision: String
    let text: String
}

struct ProjectConfiguration: Decodable, Identifiable {
    let id: String
    let title: String
    let hidden: Bool
    let revision: String
    let assistants: [String]
    let roots: [String]
    let skills: [TAProjectSkills.Skill]?

    var valid: Bool {
        !id.isEmpty && !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !revision.isEmpty &&
            Set(roots).count == roots.count && Set(assistants).count == assistants.count
    }

    func confirms(_ change: [String: String]) -> Bool {
        guard let previous = change["revision"], !previous.isEmpty, previous != revision else { return false }
        switch change["action"] {
        case "link", "unlink":
            guard let name = change["assistant"], !name.isEmpty else { return false }
            return assistants.contains(name) == (change["action"] == "link")
        case "rename": return title == change["title"]
        case "hide": return hidden
        case "show": return !hidden
        case "remove-root": return change["path"].map { !roots.contains($0) } ?? false
        case "add-root":
            guard let path = change["path"], path.hasPrefix("/") else { return false }
            let canonical = URL(fileURLWithPath: path).standardizedFileURL.path
            return roots.contains(canonical)
        default: return false
        }
    }
}

extension ChatAPI {
    func resources(_ name: String, _ section: AssistantSection) async throws -> AssistantResourcesResponse {
        // #14672: memory has its own reader of the console's shape, `ChatAPI.memory`.
        guard AssistantSection.available.contains(section), section != .instructions, section != .memory else {
            throw ChatError("This setting is unavailable on this device.")
        }
        if section == .hooks { return .init(instance: name, revision: "", entries: []) }
        let route = section == .skills ? "assistant-skills" : section.rawValue.lowercased()
        let response: AssistantResourcesResponse = try await configuration([scope(name), route])
        return try response.checked(name)
    }

    func setEnabled(_ name: String, _ section: AssistantSection, snapshot: AssistantResourcesResponse,
                    id: String, enabled: Bool) async throws -> AssistantResourcesResponse {
        guard AssistantSection.available.contains(section), section == .skills,
              !snapshot.revision.isEmpty,
              try snapshot.checked(name).entries.first(where: { $0.id == id })?.enabled != nil else {
            throw ChatError("Select a listed skill.")
        }
        let route = "assistant-skills"
        let result: AssistantResourcesResponse = try await configuration([scope(name), route], method: "PATCH",
            body: ["id": id, "action": enabled ? "enable" : "disable", "revision": snapshot.revision])
        guard !result.revision.isEmpty, try result.checked(name).entries.first(where: { $0.id == id })?.enabled == enabled else {
            throw ChatError("Trusty couldn’t confirm the change. Refresh to check.")
        }
        return result
    }

    func changeAccess(_ name: String, id: String, grant: Bool, revision: String) async throws {
        guard !revision.isEmpty, !id.isEmpty else { throw ChatError("Reload the connector registry.") }
        let response: AssistantResourcesResponse = try await configuration([scope(name), "connectors"], method: "PATCH",
            body: ["id": id, "action": grant ? "grant" : "revoke", "revision": revision])
        guard try response.checked(name).entries.first(where: { $0.id == id })?.granted == grant else {
            throw ChatError("Trusty didn’t confirm the access change. Refresh to check.")
        }
    }

    func instructions(_ name: String, current: InstructionText?, text: String, goal: String?) async throws -> InstructionText {
        let target = try scope(name)
        var route = [target, "instructions"]
        var body: [String: String]?
        var method = "GET"
        if let current {
            guard current.instance == name, !current.revision.isEmpty, text.utf8.count <= 65536 else {
                throw ChatError("Check the selected assistant and the length of the instructions.")
            }
            body = ["text": text, "revision": current.revision]
            method = "PUT"
            if let goal {
                route.append("suggest")
                method = "POST"
                body?["goal"] = goal
            }
        }
        let result: InstructionText = try await configuration(route, method: method, body: body)
        guard result.instance == name, !result.revision.isEmpty, result.text.utf8.count <= 65536,
              method != "PUT" || result.text == text else { throw ChatError("Couldn’t verify the returned instructions.") }
        return result
    }

    func ownedProjects() async throws -> [ProjectConfiguration] {
        struct ListResponse: Decodable { let projects: [ProjectConfiguration] }
        let list: ListResponse = try await configuration(["settings", "projects"])
        guard list.projects.allSatisfy(\.valid), Set(list.projects.map(\.id)).count == list.projects.count else {
            throw ChatError("Trusty couldn’t verify the project list.")
        }
        return list.projects
    }

    func createProject(_ input: String) async throws -> ProjectConfiguration {
        let title = input.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty else { throw ChatError("Enter a project name.") }
        let result: ProjectConfiguration = try await configuration(["settings", "projects"], method: "PATCH",
                                                                  body: ["action":"create", "title":title])
        guard result.valid, result.title == title, result.assistants.isEmpty, result.roots.isEmpty, !result.hidden else {
            throw ChatError("Couldn’t verify the new project. Refresh the list before trying again.")
        }
        return result
    }

    func projectConfiguration(_ project: String, change: [String: String]? = nil) async throws -> ProjectConfiguration {
        var body = change ?? [:]
        body["id"] = project
        let result: ProjectConfiguration = try await configuration(["settings", "projects"],
            method: change == nil ? "POST" : "PATCH", body: body)
        guard result.id == project, result.valid else { throw ChatError("Unexpected project response.") }
        if let change, !result.confirms(change) {
            throw ChatError("Trusty couldn’t confirm this change. Reload the project to check.")
        }
        return result
    }
}
