import CryptoKit
import LocalAuthentication
import SwiftUI
import XCTest
import os
@testable import Trusty

/// A clock the test moves by hand.
private final class PhoneTestClock: Sendable {
    private let state = OSAllocatedUnfairLock(initialState: (continuous: 500.0, wall: Date(timeIntervalSince1970: 2_000_000_000)))
    var clock: SignInClock {
        SignInClock(continuous: { self.state.withLock { $0.continuous } }, wall: { self.state.withLock { $0.wall } })
    }
    func advance(_ seconds: TimeInterval) { state.withLock { $0.continuous += seconds; $0.wall += seconds } }
    func setWall(by seconds: TimeInterval) { state.withLock { $0.wall += seconds } }
}

/// The mobile gateway in miniature: challenge, open (handle A, then C), renew (handle B), and a `probe`
/// route that answers 401 for the handles in `rejected` and checks every signature.
private final class GatewayStub: URLProtocol, @unchecked Sendable {
    struct Probe: Sendable { let handle: String; let valid: Bool }
    struct State: Sendable {
        var key = ""
        var opens = 0
        var rejected: Set<String> = []
        /// One entry per renewal, true when its proof is right.
        var renewals: [Bool] = []
        var probes: [Probe] = []
        var challengeCode = 200, renewCode = 200
        /// Sent in place of the renewal's reply.
        var renewText: String?
        /// Runs while a renewal is on its way.
        var onRenew: (@Sendable () -> Void)?
    }
    static let first = String(repeating: "a", count: 64)
    static let renewed = String(repeating: "b", count: 64)
    static let reopened = String(repeating: "c", count: 64)
    static let state = OSAllocatedUnfairLock(initialState: State())

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    private static func bytes(of request: URLRequest) -> Data {
        if let data = request.httpBody { return data }
        guard let stream = request.httpBodyStream else { return Data() }
        stream.open()
        defer { stream.close() }
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 4096)
        while true {
            let count = stream.read(&buffer, maxLength: buffer.count)
            guard count > 0 else { return data }
            data.append(buffer, count: count)
        }
    }

    private static func verifies(_ key: String, _ proof: String?, _ lines: [String]) -> Bool {
        guard let keyData = Data(base64Encoded: key), let verifier = try? P256.Signing.PublicKey(x963Representation: keyData),
              let proofData = proof.flatMap({ Data(base64Encoded: $0) }),
              let signature = try? P256.Signing.ECDSASignature(derRepresentation: proofData) else { return false }
        return verifier.isValidSignature(signature, for: Data(lines.joined(separator: "\n").utf8))
    }

    private static func answer(_ request: URLRequest) -> (Int, String) {
        let path = request.url!.path
        let body = bytes(of: request)
        let fields = (try? JSONDecoder().decode([String: String].self, from: body)) ?? [:]
        @Sendable func session(_ handle: String) -> String { #"{"session":"\#(handle)","identity":"offline-test"}"# }
        if path == "/mobile/renew" {
            let run = state.withLock { $0.onRenew }
            run?()
        }
        return state.withLock { state -> (Int, String) in
            switch path {
            case "/mobile/challenge":
                state.key = fields["key"] ?? ""
                return (state.challengeCode, #"{"challenge":"\#(String(repeating: "d", count: 64))"}"#)
            case "/mobile/session":
                state.opens += 1
                return (200, session(state.opens == 1 ? first : reopened))
            case "/mobile/renew":
                state.renewals.append(verifies(state.key, fields["proof"], ["ta-mobile-renew-v1", fields["session"] ?? "",
                                                                             fields["challenge"] ?? "", state.key]))
                return (state.renewCode, state.renewText ?? session(renewed))
            case "/api/probe":
                let handle = request.value(forHTTPHeaderField: "X-TA-Session") ?? ""
                let digest = SHA256.hash(data: body).map { String(format: "%02x", $0) }.joined()
                let lines = ["ta-request-v1", handle, request.value(forHTTPHeaderField: "X-TA-Nonce") ?? "",
                             request.httpMethod ?? "GET", path, digest]
                state.probes.append(Probe(handle: handle, valid: verifies(state.key, request.value(forHTTPHeaderField: "X-TA-Signature"), lines)))
                return (state.rejected.contains(handle) ? 401 : 200, "{}")
            default:
                return (200, #"{"default":"assistant"}"#)
            }
        }
    }

    override func startLoading() {
        let (code, text) = Self.answer(request)
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: nil, headerFields: nil)!,
                            cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

@MainActor final class SignInGateTests: XCTestCase {
    private var authCount = 0
    private var deviceUnlocked = true
    private let time = PhoneTestClock()
    private var pair: PairedMac!

    override func setUp() async throws {
        GatewayStub.state.withLock { $0 = .init() }
        let invite = try PairingInvitation(URL(string: "trustypair://pair?origin=https://grace.invalid&token=abcdefghijklmnopqrstuv")!)
        pair = try PairedMac(invitation: invite, context: LAContext())
        pair.pendingToken = nil
        pair.identity = "offline-test"
    }

    private func connectedGate() async throws -> PhoneGate {
        let record = pair!
        let gate = PhoneGate(loadPair: { record }, authorize: { [weak self] _ in self?.authCount += 1 }, handshakeConfiguration: {
            let config = URLSessionConfiguration.ephemeral
            config.protocolClasses = [GatewayStub.self]
            return config
        }, clock: time.clock, deviceUnlocked: { [weak self] in self?.deviceUnlocked ?? false })
        await gate.unlock()
        XCTAssertNotNil(gate.store, gate.issue ?? "")
        XCTAssertEqual(authCount, 1)
        return gate
    }

    private func probe(_ session: NativeSession, body: String? = nil) async throws -> Int? {
        var request = URLRequest(url: session.base.appending(path: "probe"))
        if let body {
            request.httpMethod = "POST"
            request.httpBody = Data(body.utf8)
        }
        let (_, response) = try await session.transport.data(for: session.signed(request))
        return (response as? HTTPURLResponse)?.statusCode
    }

    private func waitForLock(_ gate: PhoneGate) async throws {
        for _ in 0..<200 where gate.store != nil { try await Task.sleep(for: .milliseconds(5)) }
    }

    private func assertDropped(_ gate: PhoneGate, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertNil(gate.store, file: file, line: line)
        XCTAssertNil(gate.localCache, file: file, line: line)
        XCTAssertNil(gate.session, file: file, line: line)
        XCTAssertNil(gate.authority, file: file, line: line)
        XCTAssertFalse(gate.holdsKey, file: file, line: line)
    }

    // MARK: The window

    func testGraceSurvivesQuickBackground() async throws {
        let gate = try await connectedGate()
        let store = try XCTUnwrap(gate.store)
        gate.becameActive() // After a system prompt, with no trip to the background.
        XCTAssertEqual(store.reading.count, 0)
        gate.enteredBackground()
        time.advance(SignInWindow.away - 1)
        gate.becameActive()
        await gate.unlock()
        XCTAssertTrue(gate.store === store)
        XCTAssertTrue(gate.holdsKey)
        XCTAssertEqual(store.reading.count, 1, "the thread is read again")
        XCTAssertEqual(authCount, 1)
    }

    func testAwayLockAfterFiveMinutesWithNoTimer() async throws {
        let gate = try await connectedGate()
        gate.enteredBackground()
        time.advance(SignInWindow.away)
        gate.checkExpiry() // Before the app is active.
        assertDropped(gate)
        gate.becameActive()
        await gate.unlock()
        XCTAssertEqual(authCount, 2)
        XCTAssertNotNil(gate.store)
    }

    func testRunningTurnDoesNotResetStamps() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        gate.enteredBackground()
        time.advance(SignInWindow.away - 60)
        let status = try await probe(session) // The turn goes on signing in the background.
        XCTAssertEqual(status, 200)
        time.advance(60)
        XCTAssertThrowsError(try session.signed(URLRequest(url: session.base.appending(path: "probe"))))
        try await waitForLock(gate)
        assertDropped(gate)
    }

    func testDeviceLockOrAnUnknownLockStateDropsEverything() async throws {
        var gate = try await connectedGate()
        gate.deviceLocked()
        assertDropped(gate)
        let steps: [@MainActor (PhoneGate) -> Void] = [{ $0.enteredBackground() }, { $0.becameActive() }, { $0.checkExpiry() }]
        for step in steps {
            authCount = 0
            deviceUnlocked = true
            gate = try await connectedGate()
            deviceUnlocked = false
            step(gate)
            assertDropped(gate)
        }
    }

    func testClockSetBackDropsEverything() async throws {
        let gate = try await connectedGate()
        time.setWall(by: -3600)
        gate.checkExpiry()
        assertDropped(gate)
        XCTAssertEqual(gate.issue, SignInExpiry.clockBack.message)
    }

    func testCapLocksAndDropsEverything() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        time.advance(SignInWindow.cap)
        gate.checkExpiry()
        assertDropped(gate)
        XCTAssertEqual(gate.issue, SignInExpiry.cap.message)
        XCTAssertThrowsError(try session.signed(URLRequest(url: session.base.appending(path: "probe"))))
    }

    /// Needs the keychain, so an ad-hoc signed build (#13218).
    func testCapDeletesTranscriptKeyAndKeepsTheOwnersWords() async throws {
        let gate = try await connectedGate()
        let identity = pair.origin.absoluteString + "/offline-test"
        let thread = ThreadKey(assistant: "offline-test", thread: "cap")
        let cache = try XCTUnwrap(gate.localCache)
        await cache.save([Message(id: "1", fromUser: false, text: "before the cap")], thread: thread, version: 1)
        defer { try? ConversationCache.removeUnsent() }
        try await cache.keepUnsent(.init(key: thread, text: "Held"))
        let readable = await ConversationCache(identity: identity).read([Message].self, thread: thread)
        XCTAssertEqual(readable?.first?.text, "before the cap")
        // A copy of the files stands for one that something else kept.
        let account = SHA256.hash(data: Data(("TA-local:47617/" + identity).utf8)).map { String(format: "%02x", $0) }.joined()
        let folder = URL.cachesDirectory.appending(path: "TrustyConversationCache/v1/" + account)
        let copy = URL.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.copyItem(at: folder, to: copy)

        time.advance(SignInWindow.cap)
        gate.checkExpiry()
        XCTAssertFalse(FileManager.default.fileExists(atPath: folder.path))
        try FileManager.default.moveItem(at: copy, to: folder)
        defer { try? FileManager.default.removeItem(at: folder) }
        let later = ConversationCache(identity: identity)
        let after = await later.read([Message].self, thread: thread)
        XCTAssertNil(after)
        let unsent = try await later.readUnsent()
        XCTAssertEqual(unsent?.text, "Held")
    }

    // MARK: Renewal

    func testUnauthorizedRenewsOnceAndRetriesWithNewHandle() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        GatewayStub.state.withLock { $0.rejected = [GatewayStub.first] }
        let status = try await probe(session, body: "Hello")
        XCTAssertEqual(status, 200)
        let state = GatewayStub.state.withLock { $0 }
        XCTAssertEqual(state.renewals, [true])
        XCTAssertEqual(state.probes.map(\.handle), [GatewayStub.first, GatewayStub.renewed], "accepted once")
        XCTAssertTrue(state.probes.allSatisfy(\.valid))
        XCTAssertEqual(session.challenge, GatewayStub.renewed)
        XCTAssertNotNil(gate.store)
        XCTAssertEqual(authCount, 1)
    }

    func testRequestsAtTheSameTimeShareOneRenewal() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        GatewayStub.state.withLock { $0.rejected = [GatewayStub.first] }
        async let one = probe(session)
        async let two = probe(session)
        let codes = try await [one, two]
        XCTAssertEqual(codes, [200, 200])
        XCTAssertEqual(GatewayStub.state.withLock { $0.renewals }, [true])
    }

    func testUnknownHandleOpensOnce() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        GatewayStub.state.withLock { $0.rejected = [GatewayStub.first]; $0.renewCode = 401 }
        let status = try await probe(session)
        XCTAssertEqual(status, 200)
        XCTAssertEqual(session.challenge, GatewayStub.reopened)
        XCTAssertEqual(GatewayStub.state.withLock { $0.opens }, 2)
        XCTAssertEqual(authCount, 1)
    }

    func testSecondUnauthorizedLocks() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        GatewayStub.state.withLock { $0.rejected = [GatewayStub.first, GatewayStub.renewed] }
        let status = try await probe(session)
        XCTAssertEqual(status, 401)
        try await waitForLock(gate)
        assertDropped(gate)
        XCTAssertEqual(gate.issue, SignInExpiry.refused.message)
        let state = GatewayStub.state.withLock { $0 }
        XCTAssertEqual([state.renewals.count, state.probes.count], [1, 2])
    }

    func testUnreadableOrDeclinedRenewalLocks() async throws {
        let changes: [@Sendable (inout GatewayStub.State) -> Void] = [
            { $0.renewText = "not JSON" },
            { $0.renewText = #"{"session":"short","identity":"offline-test"}"# },
            { $0.renewText = #"{"session":"\#(GatewayStub.renewed)","identity":"another"}"# },
            { $0.renewCode = 403 },
            { $0.challengeCode = 403 }, // Revoked.
        ]
        for change in changes {
            authCount = 0
            GatewayStub.state.withLock { $0 = .init() }
            let gate = try await connectedGate()
            let session = try XCTUnwrap(gate.session)
            GatewayStub.state.withLock { $0.rejected = [GatewayStub.first]; change(&$0) }
            let status = try await probe(session)
            XCTAssertEqual(status, 401)
            XCTAssertEqual(session.challenge, GatewayStub.first)
            try await waitForLock(gate)
            assertDropped(gate)
            XCTAssertEqual(GatewayStub.state.withLock { $0.probes.count }, 1)
        }
    }

    func testBusyGatewayFailsTheRequestAndExtendsNothing() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        GatewayStub.state.withLock { $0.rejected = [GatewayStub.first]; $0.renewCode = 503 }
        do { _ = try await probe(session); XCTFail("must fail") } catch { XCTAssertTrue(error is ChatError) }
        XCTAssertNotNil(gate.store)
        XCTAssertEqual(session.challenge, GatewayStub.first)
        time.advance(SignInWindow.cap)
        gate.checkExpiry()
        assertDropped(gate)
    }

    func testRenewalThatEndsAfterTheCapIsNotUsed() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        let time = self.time
        GatewayStub.state.withLock { $0.rejected = [GatewayStub.first]; $0.onRenew = { time.advance(120) } }
        time.advance(SignInWindow.cap - 60)
        let status = try? await probe(session) // 401, or cancelled by the lock.
        XCTAssertNotEqual(status, 200)
        XCTAssertEqual(session.challenge, GatewayStub.first)
        try await waitForLock(gate)
        assertDropped(gate)
        XCTAssertEqual(gate.issue, SignInExpiry.cap.message)
    }

    func testRenewAtElevenFiftyNineStillDiesAtTwelve() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        GatewayStub.state.withLock { $0.rejected = [GatewayStub.first] }
        time.advance(SignInWindow.cap - 60)
        let status = try await probe(session)
        XCTAssertEqual(status, 200)
        XCTAssertEqual(session.challenge, GatewayStub.renewed)
        time.advance(60)
        XCTAssertThrowsError(try session.signed(URLRequest(url: session.base.appending(path: "probe")))) {
            XCTAssertEqual($0 as? SignInExpiry, .cap)
        }
        try await waitForLock(gate)
        assertDropped(gate)
    }

    // MARK: The cover

    func testCoverStandsAboveEverythingUntilHidden() throws {
        let cover = PrivacyCover()
        cover.show()
        let window = try XCTUnwrap(cover.window, "the test app has a scene")
        XCTAssertFalse(window.isHidden)
        XCTAssertGreaterThan(window.windowLevel.rawValue, UIWindow.Level.alert.rawValue)
        XCTAssertFalse(window.isKeyWindow, "the keyboard and the text field stay as they are")
        cover.show()
        XCTAssertTrue(cover.window === window)
        cover.hide()
        XCTAssertTrue(window.isHidden)
        XCTAssertNil(cover.window)
    }
}
