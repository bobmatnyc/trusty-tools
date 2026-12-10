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
                guard body.count == 1, let name = body["name"] else { return (400, [:]) }
                profileName = name
            }
            return (200, ["name": profileName, "email": "fixture@example.com", "timezone": NSNull(),
                          "location": NSNull(), "created_at": "fixture", "preferred_model": NSNull()])
        case ("GET", "/api/console/assistants/fixture/project"), ("PUT", "/api/console/assistants/fixture/project"):
            if method == "PUT" {
                guard body.count == 1, let path = body["project_dir"] else { return (400, [:]) }
                if path == "/fixture/claimed" { return (409, ["error": "Project already claimed"]) }
                project = path
            }
            return (200, ["instance": "fixture", "project_dir": project, "state": "ok", "claimed_by": NSNull()])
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
        let updated = try await api.saveProfile(old, fields: fields)
        XCTAssertEqual(updated.email, old.email)
        let fetched = try await api.readProfile()
        XCTAssertEqual(fetched.name, "Cross-client fixture")
        do {
            _ = try await api.saveProfile(old, fields: fields)
            XCTFail("Expected a conflicting field change")
        } catch { XCTAssertTrue(error.localizedDescription.contains("has changed")) }
        let root = try await api.projectRoot("fixture")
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
