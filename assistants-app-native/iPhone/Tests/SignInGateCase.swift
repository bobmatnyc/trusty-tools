import LocalAuthentication
import XCTest
import os
@testable import Trusty

/// Accepts a request and never answers it.
private final class MuteGateway: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {}
    override func stopLoading() {}
}

/// A gate with a made-up pairing, Face ID, clock and gateway.
/// Test: `SignInGateTests`, `DeviceLockTests`.
@MainActor class SignInGateCase: XCTestCase {
    var authCount = 0
    var deviceUnlocked = true
    let time = PhoneTestClock()
    var pair: PairedMac!

    override func setUp() async throws {
        GatewayStub.reset(time.clock)
        let invite = try PairingInvitation(URL(string: "trustypair://pair?origin=https://grace.invalid&token=abcdefghijklmnopqrstuv")!)
        pair = try PairedMac(invitation: invite, context: LAContext())
        pair.pendingToken = nil
        pair.identity = "offline-test"
    }

    nonisolated static func configuration(mute: Bool = false) -> URLSessionConfiguration {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = mute ? [MuteGateway.self] : [GatewayStub.self]
        return config
    }

    /// The app after a start, still locked.
    func startedGate(mute: Bool = false) -> PhoneGate {
        let record = pair!
        return PhoneGate(loadPair: { record }, authorize: { [weak self] _ in self?.authCount += 1 },
                         handshakeConfiguration: { Self.configuration(mute: mute) }, clock: time.clock,
                         deviceUnlocked: { [weak self] in self?.deviceUnlocked ?? false })
    }

    func connectedGate() async throws -> PhoneGate {
        let gate = startedGate()
        await gate.unlock()
        XCTAssertNotNil(gate.store, gate.issue ?? "")
        XCTAssertEqual(authCount, 1)
        return gate
    }

    /// Waits until the requests that a new store sends by itself are over.
    func settle() async throws {
        var seen = -1
        while true {
            let count = GatewayStub.state.withLock { $0.others }
            if count == seen { return }
            seen = count
            try await Task.sleep(for: .milliseconds(100))
        }
    }

    func exists(_ file: URL) -> Bool { FileManager.default.fileExists(atPath: file.path) }

    func probe(_ session: NativeSession, body: String? = nil) async throws -> Int? {
        var request = URLRequest(url: session.base.appending(path: "probe"))
        if let body {
            request.httpMethod = "POST"
            request.httpBody = Data(body.utf8)
        }
        let (_, response) = try await session.transport.data(for: session.signed(request))
        return (response as? HTTPURLResponse)?.statusCode
    }

    func waitForLock(_ gate: PhoneGate) async throws {
        for _ in 0..<200 where gate.store != nil { try await Task.sleep(for: .milliseconds(5)) }
    }

    func assertDropped(_ gate: PhoneGate, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertNil(gate.store, file: file, line: line)
        XCTAssertNil(gate.localCache, file: file, line: line)
        XCTAssertNil(gate.session, file: file, line: line)
        XCTAssertNil(gate.authority, file: file, line: line)
        XCTAssertFalse(gate.holdsKey, file: file, line: line)
    }

    @MainActor final class Heard { var text = "" }

    func acceptedTurn() throws -> ChatAPI.Receipt {
        let json = #"{"turn_id":"held","thread":{"id":"t","assistant":"offline-test","name":"Test","project":"Inbox"}}"#
        return try JSONDecoder().decode(ChatAPI.Receipt.self, from: Data(json.utf8))
    }
}
