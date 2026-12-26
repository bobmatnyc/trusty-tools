import Foundation
import XCTest
@testable import TrustyDesktop

/// Records the pairing request and answers `{}`.
private final class PairingTransport: URLProtocol, @unchecked Sendable {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var last = ""
    static var seen: String { lock.withLock { last } }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        guard let url = request.url, let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: nil) else { return }
        var body = Data()
        if let stream = request.httpBodyStream {
            stream.open()
            var buffer = [UInt8](repeating: 0, count: 1024)
            while case let count = stream.read(&buffer, maxLength: buffer.count), count > 0 { body.append(contentsOf: buffer.prefix(count)) }
            stream.close()
        }
        let fields = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any] ?? [:]
        let text = fields.keys.sorted().map { "\($0)=\(fields[$0] ?? "")" }.joined(separator: " ")
        Self.lock.withLock { Self.last = "\(request.httpMethod ?? "") \(url.path) \(text)" }
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data("{}".utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
}

/// Why: a device reads an assistant's knowledge only after the switch for both was turned on here (#14391, #14438).
/// What: the state from the gateway and the request of the switch. The row itself needs a look at the Mac app.
/// Test: this file.
final class PairedDevicesTests: XCTestCase {
    func testTheKnowledgeSwitchFollowsTheGateway() throws {
        let status = #"{"devices":[{"id":"a","fingerprint":"f","workspace":true,"okg_assistants":[]},{"id":"b","fingerprint":"f","okg_assistants":["second","gone"]},{"id":"c","fingerprint":"f","okg":true}],"pending":[]}"#
        let devices = try JSONDecoder().decode(MobileStatus.self, from: Data(status.utf8)).devices
        let files = MobileDevice.Access(name: "Read and edit workspace files", operation: "workspace", on: true)
        func knowledge(_ name: String, _ on: Bool) -> MobileDevice.Access { .init(name: "Read knowledge (OKG): " + name, operation: "okg", assistant: name, on: on, note: "This device can browse and open what \(name) knows, including text from your messages and files.") }
        let shown = devices.map { $0.access(["sample", "second", "has.dot"]) }
        XCTAssertEqual(shown[0], [files, knowledge("sample", false), knowledge("second", false)], "all off")
        XCTAssertEqual(shown[1], [knowledge("sample", false), knowledge("second", true), knowledge("gone", true)], "one on, and one that is on without an assistant")
        XCTAssertEqual(shown[2], [], "an older gateway's switch for all is not shown")
        XCTAssertEqual(Set(shown[1].map(\.id)).count, 3)
    }

    @MainActor func testTheSwitchSendsTheDeviceTheAssistantAndItsNewState() async throws {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [PairingTransport.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "pairing", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: configuration)
        defer { session.close() }
        let id = String(repeating: "a", count: 64)
        _ = try await ChatAPI(session: session).pairingRequest("okg", id: id, assistant: "sample", enabled: true)
        XCTAssertEqual(PairingTransport.seen, "POST /api/paired-devices/okg assistant=sample enabled=1 id=" + id)
    }
}
