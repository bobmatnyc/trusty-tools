import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

/// Records the pairing request; answers a status with `status` and the rest with `{}`.
private final class PairingTransport: URLProtocol, @unchecked Sendable {
    private static let lock = NSLock()
    nonisolated(unsafe) private static var last = ""
    static var seen: String { lock.withLock { last } }
    nonisolated(unsafe) private static var devices = "{}"
    static var status: String { get { lock.withLock { devices } } set { lock.withLock { devices = newValue } } }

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
        client?.urlProtocol(self, didLoad: Data((url.lastPathComponent == "status" ? Self.status : "{}").utf8))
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
        // #14907: the switch shows the name capitalized ("Second"); `assistant:` keeps the id.
        func knowledge(_ name: String, _ on: Bool) -> MobileDevice.Access {
            let shown = name.prefix(1).uppercased() + name.dropFirst()
            return .init(name: "Read knowledge (OKG): " + shown, operation: "okg", assistant: name, on: on, note: "This device can browse and open what \(shown) knows, including text from your messages and files.")
        }
        var gone = knowledge("gone", true)
        gone.note = "No assistant has this name now. This device could read a new assistant with this name."
        XCTAssertEqual(devices[1].access([]), [knowledge("second", true), knowledge("gone", true)], "the assistants are not known yet")
        let shown = devices.map { $0.access(["sample", "second", "has.dot"]) }
        XCTAssertEqual(shown[0], [files, knowledge("sample", false), knowledge("second", false)], "all off")
        XCTAssertEqual(shown[1], [knowledge("sample", false), knowledge("second", true), gone], "one on, and one that is on without an assistant")
        XCTAssertEqual(shown[2], [], "an older gateway's switch for all is not shown")
        XCTAssertEqual(Set(shown[1].map(\.id)).count, 3)
    }

    func testAnOlderGatewayIsNamedAsOpenToEveryAssistant() throws {
        func device(_ fields: String) throws -> MobileDevice { try JSONDecoder().decode(MobileDevice.self, from: Data(#"{"id":"a","fingerprint":"f"\#(fields)}"#.utf8)) }
        for old in ["", #","okg":true"#, #","workspace":true,"okg":false"#] {
            XCTAssertEqual(try device(old).warning, "The mobile gateway on this Mac needs an update. Until then, this device may be able to read what every assistant knows.", old)
        }
        XCTAssertNil(try device(#","okg_assistants":[]"#).warning)
        XCTAssertNil(try device(#","okg_assistants":["sample"]"#).warning)
    }

    /// The real pane. Writes `<name>.png` into the folder `TA_PAIRED_PICTURES` names, when it is set; the look is judged there.
    @MainActor func testThePaneWithANewAndAnOldGateway() async throws {
        let session = Self.session()
        defer { session.close(); PairingTransport.status = "{}" }
        let row = #""id":"\#(String(repeating: "a", count: 64))","fingerprint":"0123456789abcdef","workspace":false"#
        for (name, more) in [("switches", #","okg_assistants":["second","gone"]"#), ("old-gateway", "")] {
            for dark in [false, true] {
                PairingTransport.status = #"{"devices":[{\#(row)\#(more)}],"pending":[]}"#
                let size = CGSize(width: 720, height: 560)
                let host = NSHostingView(rootView: PairedDevicesView(api: ChatAPI(session: session), assistants: ["sample", "second", "third"], dismiss: {})
                    .frame(width: size.width, height: size.height))
                let window = NSWindow(contentRect: CGRect(origin: .zero, size: size), styleMask: [.borderless], backing: .buffered, defer: false)
                window.isReleasedWhenClosed = false
                window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
                window.contentView = host
                window.alphaValue = 0
                window.orderBack(nil)
                defer { window.orderOut(nil); window.contentView = nil }
                try await Task.sleep(for: .milliseconds(800))
                host.layoutSubtreeIfNeeded()
                XCTAssertLessThanOrEqual(host.fittingSize.width, size.width)
                let image = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
                host.cacheDisplay(in: host.bounds, to: image)
                guard let folder = ProcessInfo.processInfo.environment["TA_PAIRED_PICTURES"] else { continue }
                try XCTUnwrap(image.representation(using: .png, properties: [:]))
                    .write(to: URL(fileURLWithPath: folder).appending(path: "mac-\(name)-\(dark ? "dark" : "light").png"))
            }
        }
    }

    @MainActor private static func session() -> NativeSession {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [PairingTransport.self]
        return NativeSession(port: 1, signer: .init(), challenge: "pairing", process: Process(),
                             input: Pipe().fileHandleForWriting, configuration: configuration)
    }

    @MainActor func testTheSwitchSendsTheDeviceTheAssistantAndItsNewState() async throws {
        let session = Self.session()
        defer { session.close() }
        let id = String(repeating: "a", count: 64)
        _ = try await ChatAPI(session: session).pairingRequest("okg", id: id, assistant: "sample", enabled: true)
        XCTAssertEqual(PairingTransport.seen, "POST /api/paired-devices/okg assistant=sample enabled=1 id=" + id)
    }
}
