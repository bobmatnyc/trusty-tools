import CryptoKit
import Foundation
import XCTest
@testable import TrustyDesktop

private final class WorkspaceDatesTransport: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}

    override func startLoading() {
        guard let url = request.url,
              request.value(forHTTPHeaderField: "X-TA-Signature") != nil else {
            client?.urlProtocol(self, didFailWithError: URLError(.userAuthenticationRequired))
            return
        }
        let json: String
        switch (request.httpMethod, url.path) {
        case ("POST", "/api/workspace/files"):
            json = #"{"root":"0","path":"","entries":[{"name":"notes.md","dir":false,"size":32}]}"#
        case ("GET", "/api/assistants/demo/threads/t"):
            json = """
            {"turns":[{"turn_id":"turn_1","text":"Read this","reply":"Done","at":1700000000,
             "attachments":[{"id":"a","name":"upload.md","size":32}],
             "files":[{"name":"result.md","size":16,"kind":"document"}]}]}
            """
        default:
            client?.urlProtocol(self, didFailWithError: URLError(.unsupportedURL))
            return
        }
        let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(json.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
}

final class WorkspaceDatesTests: XCTestCase {
    func testMediaUsesOnlyDatesSuppliedBySignedResponses() async throws {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [WorkspaceDatesTransport.self]
        let session = NativeSession(port: 9000, signer: P256.Signing.PrivateKey(), challenge: "workspace-test",
                                    process: Process(), input: Pipe().fileHandleForWriting, configuration: config)
        let api = ChatAPI(session: session)
        let docs = try await api.workspaceFiles(root: "0", path: "")
        let files = try await api.workspaceTurnFiles(ThreadKey(assistant: "demo", thread: "t"))
        XCTAssertEqual(docs.map(\.name), ["notes.md"])
        XCTAssertNil(docs[0].submittedAt)
        XCTAssertEqual(files.map(\.name), ["upload.md", "result.md"])
        let shareTime = Date(timeIntervalSince1970: 1_700_000_000)
        XCTAssertEqual(files.map(\.submittedAt), [shareTime, shareTime])
        for item in docs + files {
            XCTAssertNil(item.createdAt)
            XCTAssertNil(item.modifiedAt)
        }
    }
}
