import Foundation
import XCTest
@testable import TrustyDesktop

private final class SettingsDirectoryTransport: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        guard let url = request.url, url.path == "/api/assistants", request.httpMethod == "GET",
              request.value(forHTTPHeaderField: "X-TA-Signature") != nil,
              request.value(forHTTPHeaderField: "X-TA-Nonce") != nil else {
            client?.urlProtocol(self, didFailWithError: URLError(.badServerResponse))
            return
        }
        let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(#"{"default":"izzie","label":"Preview build","assistants":[]}"#.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}
}

final class WorkspaceSettingsTests: XCTestCase {
    @MainActor
    func testSettingsReadsDefaultAssistantAndBuildLabelFromSignedService() async throws {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [SettingsDirectoryTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "settings", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: configuration)
        defer { session.close() }
        let result = try await ChatAPI(session: session).agents()
        XCTAssertEqual(result.default, "izzie")
        XCTAssertEqual(result.label, "Preview build")
    }

    func testSettingsDistinguishMissingRoutesFromAccountState() throws {
        let body = Data("reserved service key\n".utf8)
        let profile = ["settings", "profile"]
        let message = try XCTUnwrap(ChatAPI.settingsIssue(profile, status: 400, data: body))
        XCTAssertTrue(message.contains("profile"))
        XCTAssertTrue(message.contains("updated"))
        for agent in ["izzie", "cto-assistant"] {
            let path = [agent, "sign-ins"]
            let issue = try XCTUnwrap(ChatAPI.settingsIssue(path, status: 400, data: body))
            // #14907: the message shows the capitalized name, never the raw id.
            XCTAssertTrue(issue.contains(AssistantName.display(agent)))
            XCTAssertFalse(issue.contains(agent))
            XCTAssertFalse(issue.contains("No linked accounts"))
            XCTAssertFalse(issue.contains("400"))
            XCTAssertFalse(issue.contains("reserved service key"))
            XCTAssertTrue(ChatAPI.settingsIssue(path, status: 503, data: body)?.contains("Try again") == true)
        }
        XCTAssertNil(ChatAPI.settingsIssue(profile, status: 400, data: Data("invalid".utf8)))
        XCTAssertTrue(ChatAPI.settingsIssue(profile, status: 404, data: Data(#"{"kind":"not_found"}"#.utf8))?.contains("set up") == true)
        XCTAssertTrue(ChatAPI.settingsIssue(profile, status: 409, data: Data(#"{"kind":"stale_revision"}"#.utf8))?.contains("Reload") == true)
    }

    func testOlderDirectoryWithoutBuildLabelStillLoads() throws {
        let payload = Data(#"{"default":"assistant"}"#.utf8)
        let result = try JSONDecoder().decode(ChatAPI.Agents.self, from: payload)
        XCTAssertNil(result.label)
    }
}

private final class ConfigFixture: URLProtocol, @unchecked Sendable {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var profileName = "Fixture user"
    nonisolated(unsafe) private static var project = "/fixture/old"

    static func reset() {
        lock.withLock { profileName = "Fixture user"; project = "/fixture/old" }
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}

    override func startLoading() {
        var recorded = request
        if let stream = request.httpBodyStream {
            stream.open()
            defer { stream.close() }
            var bytes = Data()
            var buffer = [UInt8](repeating: 0, count: 1024)
            while true {
                let count = stream.read(&buffer, maxLength: buffer.count)
                if count <= 0 { break }
                bytes.append(contentsOf: buffer.prefix(count))
            }
            recorded.httpBody = bytes
        }
        let result = Self.lock.withLock { Self.reply(recorded) }
        let response = HTTPURLResponse(url: request.url!, statusCode: result.0, httpVersion: nil, headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: try! JSONSerialization.data(withJSONObject: result.1))
        client?.urlProtocolDidFinishLoading(self)
    }

    static private func reply(_ request: URLRequest) -> (Int, [String: Any]) {
        guard request.value(forHTTPHeaderField: "X-TA-Nonce") != nil,
              request.value(forHTTPHeaderField: "X-TA-Signature") != nil else { return (403, [:]) }
        let origin = "http://127.0.0.1:17956"
        let method = request.httpMethod ?? ""
        if method != "GET", request.value(forHTTPHeaderField: "Origin") != origin { return (403, [:]) }
        let body = (try? JSONDecoder().decode([String: String].self, from: request.httpBody ?? Data())) ?? [:]
        let path = request.url!.path
        switch (method, path) {
        case ("GET", "/api/assistants"): return (200, ["default": "fixture", "backend": "console " + origin])
        case ("PATCH", "/api/console/assistants/settings/profile"), ("GET", "/api/console/assistants/settings/profile"):
            if method == "PATCH" {
                guard body.count == 2, body["revision"] == "profile1", let name = body["name"] else { return (400, [:]) }
                profileName = name
            }
            return (200, ["revision": "profile1", "name": profileName, "email": "fixture@example.com", "timezone": NSNull(),
                          "location": NSNull(), "created_at": "fixture", "preferred_model": NSNull()])
        case ("GET", "/api/console/assistants/fixture/project"), ("PUT", "/api/console/assistants/fixture/project"):
            if method == "PUT" {
                guard body.count == 2, body["revision"] == "root1", let path = body["project_dir"] else { return (400, [:]) }
                if path == "/fixture/claimed" { return (409, ["error": "Project already claimed"]) }
                project = path
            }
            return (200, ["revision": "root1", "instance": "fixture", "project_dir": project, "state": "ok", "claimed_by": NSNull()])
        case ("GET", "/api/console/assistants/fixture/search-indexes"):
            return (200, ["instance": "fixture", "project_dir": project, "indexes": [
                ["index_id": "fixture-docs", "root_path": project, "state": "ready", "pinned": true]
            ]])
        case ("GET", "/api/console/assistants/fixture/skills"):
            return (200, ["instance": "fixture", "project_dir": project, "skills": [
                ["name": "Fixture skill", "source": "claude", "path": ".claude/skills/fixture/SKILL.md"]
            ]])
        case ("GET", "/api/console/assistants/fixture/sign-ins"):
            return (200, ["instance": "fixture", "accounts": [
                ["provider": "fixture-service", "identity": "fixture-account", "state": "signed_in"]
            ]])
        case ("GET", "/api/console/assistants/fixture/instructions"):
            return (200, ["instance":"fixture","revision":"v1","text":"Original"])
        case ("POST", "/api/console/assistants/fixture/instructions/suggest"):
            guard body["revision"] == "v1", body["goal"] == "clarify" else { return (409, [:]) }
            return (200, ["instance":"fixture","revision":"v1","text":"Suggested"])
        case ("PUT", "/api/console/assistants/fixture/instructions"):
            guard body["revision"] == "v1", let text = body["text"] else { return (409, [:]) }
            return (200, ["instance":"fixture","revision":"v2","text":text])
        case ("GET", "/api/console/assistants/fixture/assistant-skills"):
            return (200, ["instance":"fixture","revision":"v1","entries":[["id":"configured","title":"Example","enabled":false]]])
        case ("PATCH", "/api/console/assistants/fixture/assistant-skills"):
            guard body == ["id":"configured","revision":"v1","action":"enable"] else { return (409, [:]) }
            return (200, ["instance":"fixture","revision":"v2","entries":[["id":"configured","title":"Example","enabled":true]]])
        case ("PATCH", "/api/console/assistants/fixture/connectors"):
            guard body["revision"] == "v1", body["id"] == "registered", body["action"] == "grant" else { return (403, [:]) }
            return (200, ["instance":"fixture","revision":"v2","entries":[["id":"registered","title":"Example","granted":true]]])
        case ("POST", "/api/console/assistants/viewer/media/share"):
            guard body["channel"] == nil, body["destination"] == "viewer", let id = body["request_id"] else { return (403, [:]) }
            return (200, ["instance":"viewer","request_id":id,"thread":"thr_0123456789abcdef","attachment":"copy"])
        case ("GET", "/api/assistants/viewer/threads/thr_0123456789abcdef"):
            return (200, ["turns":[["turn_id":"share1","text":"","reply":"",
                                   "attachments":[["id":"copy","name":"f","size":5]]]]])
        case ("POST", "/api/console/assistants/fixture/media/share"):
            guard let channel = body["channel"], let id = body["request_id"], body["source_assistant"] == "fixture",
                  body["turn"] == "turn1", body["attachment"] == "att1" else { return (403, [:]) }
            return (200, ["instance":"fixture","channel":channel,"request_id":id,"receipt":"sample",
                          "status":channel == "ready" ? "sent" : "queued"])
        case ("GET", "/api/console/assistants/settings/projects"):
            return (200, ["projects":[["id":"server-id","title":"Planning","hidden":true,"revision":"v1","roots":[],"assistants":[]]]])
        case ("PATCH", "/api/console/assistants/settings/projects"):
            if body == ["action":"create","title":"Planning"] {
                return (200, ["id":"server-id","title":"Planning","hidden":false,"revision":"v1","roots":[],"assistants":[]])
            }
            guard body["id"] == "Alpha", body["revision"] == "v1" else { return (409, ["kind":"stale_revision"]) }
            return (200, ["id":"Alpha","title":"Display name","hidden":false,"revision":"v2","roots":["/alpha"],"assistants":["fixture"],"skills":[]])
        case ("POST", "/api/console/assistants/settings/projects"):
            guard body == ["id":"Alpha"] else { return (400, [:]) }
            return (200, ["id":"Alpha","title":"Display name","hidden":false,"revision":"v1","roots":["/alpha"],"assistants":["fixture"],
                          "skills":[["name":"Guide","source":"project","path":"skills/guide/SKILL.md"]]])
        default: return (404, [:])
        }
    }
}

extension WorkspaceSettingsTests {
    @MainActor
    func testConfigurationWritesRoundTripThroughSignedContract() async throws {
        ConfigFixture.reset()
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [ConfigFixture.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "config", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: config)
        defer { session.close() }
        let api = ChatAPI(session: session)
        let old = try await api.readProfile()
        var fields = old.fields
        fields[.name] = "Cross-client fixture"
        for token in [nil, "", "stale"] as [String?] {
            var changed = old
            changed.revision = token
            do {
                _ = try await api.saveProfile(changed, fields: fields)
                XCTFail("Accepted obsolete or missing profile revision")
            } catch { XCTAssertTrue(error.localizedDescription.contains("Reload") || error.localizedDescription.contains("update")) }
        }
        let updated = try await api.saveProfile(old, fields: fields)
        XCTAssertEqual(updated.email, old.email)
        let fetched = try await api.readProfile()
        XCTAssertEqual(fetched.name, "Cross-client fixture")
        do {
            _ = try await api.saveProfile(old, fields: fields)
            XCTFail("Expected a conflicting field change")
        } catch { XCTAssertTrue(error.localizedDescription.contains("has changed")) }
        let root = try await api.projectRoot("fixture")
        var stale = root
        stale.revision = "stale"
        do {
            _ = try await api.setProjectRoot(stale, path: "/fixture/revised")
            XCTFail("Stale root revision accepted")
        } catch { XCTAssertTrue(error.localizedDescription.contains("Reload")) }
        let new = try await api.setProjectRoot(root, path: "/fixture/revised")
        XCTAssertEqual(new.project_dir, "/fixture/revised")
        let indexes = try await api.projectIndexes("fixture")
        XCTAssertEqual(indexes.indexes.first?.root_path, new.project_dir)
        let skills = try await api.projectSkills("fixture")
        XCTAssertEqual(skills.skills.first?.source, "claude")
        let accounts = try await api.signIns("fixture")
        XCTAssertEqual(accounts.accounts.first?.state, "signed_in")
        do {
            _ = try await api.setProjectRoot(new, path: "/fixture/claimed")
            XCTFail("Expected the service's claim conflict")
        } catch { XCTAssertEqual(error.localizedDescription, "Project already claimed") }
    }
}

extension WorkspaceSettingsTests {
    @MainActor
    func testUnconfirmedProjectChangesAndIncompleteMedia() async throws {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [ConfigFixture.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "review", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: config)
        defer { session.close() }
        let api = ChatAPI(session: session)
        XCTAssertNil(ProjectPane.emptyRootsMessage(nil))
        XCTAssertNotNil(ProjectPane.emptyRootsMessage(.init(id: "Alpha", title: "Planning", hidden: false, revision: "v1", assistants: [], roots: [], skills: [])))
        for change in [["action":"add-root","path":"/missing"], ["action":"link","assistant":"other"],
                       ["action":"unlink","assistant":"fixture"]] {
            do {
                _ = try await api.projectConfiguration("Alpha", change: change.merging(["revision":"v1"]) { a, _ in a })
                XCTFail("Accepted unchanged project data")
            } catch { XCTAssertTrue(error.localizedDescription.contains("confirm")) }
        }
        _ = try await api.projectConfiguration("Alpha", change: ["revision":"v1","action":"link","assistant":"fixture"])
        var file = WorkspaceFile(root: "", path: "f", name: "f", isDirectory: false, size: 5,
                                 source: "Attachment", thread: ThreadKey(assistant: "fixture", thread: "thread1"))
        for missing in ["original message", "attachment"] {
            do {
                try await api.shareInViewer(file, with: "viewer", requestID: UUID())
                XCTFail("Incomplete source reached the viewer")
            } catch { XCTAssertTrue(error.localizedDescription.contains(missing)) }
            file.turnID = "turn1"
        }
        file.source = "Produced file"
        try await api.shareInViewer(file, with: "viewer", requestID: UUID())
    }

    @MainActor
    func testFullPaneContracts() async throws {
        XCTAssertEqual(AssetTab.allCases.map(\.rawValue), ["Assistants","Projects","Threads","Media"])
        XCTAssertEqual(AssistantSection.available.map(\.rawValue), ["Instructions","Channels","Connectors","Hooks","Skills","Memory"])
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [ConfigFixture.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "test", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: config)
        defer { session.close() }
        let api = ChatAPI(session: session)
        let original = try await api.instructions("fixture", current: nil, text: "", goal: nil)
        let suggested = try await api.instructions("fixture", current: original, text: original.text, goal: "clarify")
        XCTAssertEqual(suggested.text, "Suggested")
        let unchanged = try await api.instructions("fixture", current: nil, text: "", goal: nil)
        XCTAssertEqual(unchanged.text, "Original")
        let saved = try await api.instructions("fixture", current: original, text: "Edited", goal: nil)
        XCTAssertEqual(saved.revision, "v2")
        do {
            // #14672: memory is read by `ChatAPI.memory` in the console's shape, never as resources.
            _ = try await api.resources("fixture", .memory)
            XCTFail("Read memory as proposed resources")
        } catch { XCTAssertTrue(error.localizedDescription.contains("unavailable")) }
        try await api.changeAccess("fixture", id: "registered", grant: true, revision: "v1")
        let hooks = try await api.resources("fixture", .hooks)
        XCTAssertTrue(hooks.entries.isEmpty)
        do {
            let kind = AssistantSection.skills
            let available = try await api.resources("fixture", kind)
            let updated = try await api.setEnabled("fixture", kind, snapshot: available, id: "configured", enabled: true)
            XCTAssertEqual(updated.entries.first?.enabled, true)
            do {
                _ = try await api.setEnabled("fixture", kind, snapshot: available, id: "unknown", enabled: true)
                XCTFail("Accepted an unknown ID")
            } catch { XCTAssertTrue(error.localizedDescription.contains("listed")) }
        }
        let created = try await api.createProject(" Planning ")
        XCTAssertEqual(created.id, "server-id")
        XCTAssertTrue(created.roots.isEmpty && created.assistants.isEmpty)
        let list = try await api.ownedProjects()
        XCTAssertEqual(list.map(\.id), ["server-id"])
        XCTAssertTrue(list[0].hidden)
        let project = try await api.projectConfiguration("Alpha")
        XCTAssertEqual(project.title, "Display name")
        for change in [["action":"rename","title":"Display name"], ["action":"show"],
                       ["action":"add-root","path":"/alpha/"], ["action":"remove-root","path":"/other"],
                       ["action":"link","assistant":"fixture"], ["action":"unlink","assistant":"other"]] {
            _ = try await api.projectConfiguration(project.id, change: change.merging(["revision":project.revision]) { a,_ in a })
        }
        do {
            _ = try await api.projectConfiguration(project.id, change: ["action":"hide", "revision":"stale"])
            XCTFail("Accepted stale project change")
        } catch { XCTAssertTrue(error.localizedDescription.contains("Reload")) }
        XCTAssertEqual(project.skills?.first?.path, "skills/guide/SKILL.md")
        let file = WorkspaceFile(root: "", path: "f", name: "f", isDirectory: false, size: 5,
                                 thread: ThreadKey(assistant: "fixture", thread: "thread1"), turnID: "turn1", attachmentID: "att1")
        try await api.shareInViewer(file, with: "viewer", requestID: UUID())
        let missing = WorkspaceFile(root: "docs", path: "other.pdf", name: "other.pdf", isDirectory: false, size: 42)
        do {
            try await api.shareInViewer(missing, with: "viewer", requestID: UUID())
            XCTFail("Accepted a different file")
        } catch { XCTAssertTrue(error.localizedDescription.contains("appeared")) }
        for id in ["ready", "waiting"] {
            let channel = ResourceEntry(id: id, title: "Fixture", detail: nil, granted: nil, send_enabled: true, enabled: true)
            do {
                try await api.sendMedia(file, from: "fixture", channel: channel, revision: "v1", requestID: UUID())
                XCTAssertEqual(id, "ready")
            } catch { XCTAssertEqual(id, "waiting"); XCTAssertTrue(error.localizedDescription.contains("confirmed")) }
        }
    }

    func testMediaGroupingAndThreadDatesUseAssistantScopedIDs() {
        let one = ThreadItem(id: "same", assistant: "one", name: "B", project: "Alpha", needs_user_input: nil, parent: nil, created: 30)
        let two = ThreadItem(id: "same", assistant: "two", name: "A", project: "Beta", needs_user_input: nil, parent: nil, updated: 40)
        XCTAssertEqual([one,two].sorted(by: ThreadOrder.modified.precedes).first?.key, two.key)
        let files = [one,two].map { WorkspaceFile(root: "", path: "f", name: "f", isDirectory: false, size: 4, thread: $0.key) }
        let groups = MediaSection.group(files, threads: [one,two])
        XCTAssertEqual(groups.map(\.id), ["Alpha","Beta"])
        XCTAssertEqual(groups.flatMap(\.files), files)
    }
}
