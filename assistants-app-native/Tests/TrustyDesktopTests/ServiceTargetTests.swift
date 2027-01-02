import CryptoKit
import Foundation
import LocalAuthentication
import XCTest
import os
@testable import TrustyDesktop

/// The production gateway in miniature, behind a URLProtocol, so no request leaves the process (#14728).
/// It follows the /mobile routes of mobile_gateway.py: enroll answers 202 until the host approves, challenge
/// and session open a handle for a valid `ta-mobile-session-v1` proof, and `/api/probe` checks a request signature.
final class ProdGatewayStub: URLProtocol, @unchecked Sendable {
    enum Mode: Sendable { case gateway, status(Int), failure(URLError.Code) }
    struct Probe: Sendable, Equatable { let handle: String; let valid: Bool }
    struct State: Sendable {
        var mode: Mode = .gateway
        /// 202 answers before the host approves.
        var pendingEnrolls = 0
        /// Every URL that a request named, in order.
        var urls: [URL] = []
        var key = ""
        var sessionProofs: [Bool] = []
        var probes: [Probe] = []
        /// Every /api request gets a 401, as after the handle's hour.
        var refuseAPI = false
        var paths: [String] { urls.map(\.path) }
    }
    static let handle = String(repeating: "e", count: 64)
    static let challenge = String(repeating: "d", count: 64)
    static let identity = "prod-fixture"
    static let state = OSAllocatedUnfairLock(initialState: State())

    static func reset(_ mode: Mode = .gateway, pendingEnrolls: Int = 0, key: String = "") {
        state.withLock { $0 = State(mode: mode, pendingEnrolls: pendingEnrolls, key: key) }
    }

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

    private static func answer(_ request: URLRequest, _ body: Data) -> (Int, String) {
        let path = request.url?.path ?? ""
        let fields = (try? JSONDecoder().decode([String: String].self, from: body)) ?? [:]
        return state.withLock { state -> (Int, String) in
            switch path {
            case "/mobile/enroll":
                state.key = fields["key"] ?? ""
                if state.pendingEnrolls > 0 {
                    state.pendingEnrolls -= 1
                    return (202, #"{"pending":true}"#)
                }
                return (200, #"{"identity":"\#(identity)"}"#)
            case "/mobile/challenge":
                guard fields["key"] == state.key else { return (403, "{}") }
                return (200, #"{"challenge":"\#(challenge)"}"#)
            case "/mobile/session":
                let valid = verifies(state.key, fields["proof"], [PairingWire.openDomain, challenge, state.key])
                state.sessionProofs.append(valid)
                return valid ? (200, #"{"session":"\#(handle)","identity":"\#(identity)"}"#) : (403, "{}")
            case "/api/probe":
                let named = request.value(forHTTPHeaderField: "X-TA-Session") ?? ""
                let digest = SHA256.hash(data: body).map { String(format: "%02x", $0) }.joined()
                let lines = ["ta-request-v1", named, request.value(forHTTPHeaderField: "X-TA-Nonce") ?? "",
                             request.httpMethod ?? "GET", path, digest]
                let valid = verifies(state.key, request.value(forHTTPHeaderField: "X-TA-Signature"), lines)
                state.probes.append(Probe(handle: named, valid: valid))
                return (valid && named == handle && !state.refuseAPI ? 200 : 401, "{}")
            default:
                return (404, "{}")
            }
        }
    }

    override func startLoading() {
        guard let url = request.url else { return }
        let mode = Self.state.withLock { state -> Mode in
            state.urls.append(url)
            return state.mode
        }
        let answer: (code: Int, text: String)
        switch mode {
        case .failure(let failure):
            client?.urlProtocol(self, didFailWithError: URLError(failure))
            return
        case .status(let status): answer = (status, "<html>Bad Gateway</html>")
        case .gateway: answer = Self.answer(request, Self.bytes(of: request))
        }
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: url, statusCode: answer.code, httpVersion: nil, headerFields: nil)!,
                            cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(answer.text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

/// A Prod pairing kept in memory instead of the Keychain.
private final class MemoryPairing: Sendable {
    let saved = OSAllocatedUnfairLock<ProdPairing?>(initialState: nil)
    var store: PairingStore {
        PairingStore(load: { self.saved.withLock { $0 } }, save: { pairing in self.saved.withLock { $0 = pairing } },
                     forget: { self.saved.withLock { $0 = nil } })
    }
}

/// What the gate asked for; Dev must never be opened while Prod is chosen.
@MainActor private final class Calls {
    var dev = 0
    var authorize = 0
}

/// Software keys in place of the Secure Enclave; the protocol is the same.
@MainActor private let softwareKeys = ProdDeviceKeys(create: { _ in
    let key = P256.Signing.PrivateKey()
    return (key.rawRepresentation, key.publicKey.x963Representation.base64EncodedString())
}, unlock: { blob, _ in .session(try P256.Signing.PrivateKey(rawRepresentation: blob)) })

/// The Prod origin of these tests. The app reads its own from local config; no source names a real host.
private let fixtureOrigin = URL(string: "https://prod.example.invalid")!

private func isProd(_ url: URL) -> Bool { ServiceTarget.isProd(url, origin: fixtureOrigin) }

@MainActor private func stubbedSignIn(_ pairing: MemoryPairing, unsent: URL) -> ProdSignIn {
    var signIn = ProdSignIn(origin: fixtureOrigin, store: pairing.store, unsentFile: unsent)
    signIn.keys = softwareKeys
    signIn.configuration = {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [ProdGatewayStub.self]
        return config
    }
    signIn.poll = .milliseconds(10)
    signIn.approvalWait = .seconds(5)
    return signIn
}

private func prodInvite() throws -> PairingInvitation {
    try PairingInvitation(prodLink())
}

private func prodLink(origin: String = fixtureOrigin.absoluteString) -> URL {
    URL(string: "trustypair://pair?origin=\(origin)&token=\(String(repeating: "7", count: 64))")!
}

@MainActor final class ServiceTargetTests: XCTestCase {
    private var caches: OwnCaches!
    private var root: URL { caches.root }
    private let keychain = FakeKeychain()
    private var suite = ""
    private var defaults: UserDefaults!

    override func setUp() async throws {
        caches = OwnCaches()
        suite = "service-target-tests-" + UUID().uuidString
        defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        ProdGatewayStub.reset()
    }

    override func tearDown() async throws {
        defaults.removePersistentDomain(forName: suite)
        await caches.remove()
    }

    private func storage(_ target: ServiceTarget) -> ServiceStorage {
        ServiceStorage(target, caches: root.appending(path: "Caches"), support: root.appending(path: "Support"))
    }

    private func makeGate(_ calls: Calls = Calls(), _ pairing: MemoryPairing = MemoryPairing(),
                          prodOrigin: URL? = fixtureOrigin) -> SessionGate {
        let root = self.root, caches = self.caches!, discard = keychain.discardSaved
        let connect = ServiceConnect(
            storage: { ServiceStorage($0, caches: root.appending(path: "Caches"), support: root.appending(path: "Support"),
                                      discardSaved: discard) },
            authorize: { _, _ in calls.authorize += 1 },
            openDev: { _, _, _ in
                calls.dev += 1
                throw ChatError("Dev must not be opened in this test.")
            },
            prodOrigin: prodOrigin,
            prod: { storage, _ in stubbedSignIn(pairing, unsent: storage.unsentFile) })
        return SessionGate(record: SignInRecord(root: root, discardSaved: discard), model: nil, defaults: defaults, connect: connect,
                           cache: { caches.cache(in: $0, identity: $1) })
    }

    private func devSession() -> NativeSession {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [ProdGatewayStub.self]
        return NativeSession(port: 1, signer: .init(), challenge: "dev", process: Process(),
                             input: Pipe().fileHandleForWriting, configuration: config)
    }

    // MARK: 1. A visible choice that outlives a restart

    func testTheChoiceOutlivesARestart() {
        XCTAssertEqual(ServiceTarget.stored(in: defaults), .dev)
        ServiceTarget.prod.store(in: defaults)
        XCTAssertEqual(ServiceTarget.stored(in: defaults), .prod)
        XCTAssertEqual(makeGate().target, .prod)
    }

    func testAnUnknownStoredChoiceIsDev() {
        defaults.set("staging", forKey: ServiceTarget.defaultsKey)
        XCTAssertEqual(ServiceTarget.stored(in: defaults), .dev)
    }

    func testSwitchingLocksAndTheChoiceOutlivesARestart() {
        let gate = makeGate()
        defer { gate.lock() }
        gate.start(devSession(), owner: "dev-key")
        XCTAssertNotNil(gate.store)
        gate.choose(.prod)
        XCTAssertNil(gate.store)
        XCTAssertNil(gate.session)
        XCTAssertEqual(gate.target, .prod)
        XCTAssertEqual(gate.storage.target, .prod)
        let restarted = makeGate()
        XCTAssertEqual(restarted.target, .prod)
        XCTAssertEqual(restarted.storage.target, .prod)
    }

    func testSwitchingWithUnsentWordsIsRefused() {
        let gate = makeGate()
        defer { gate.lock() }
        gate.start(devSession(), owner: "dev-key")
        gate.draftBox.drafts[ThreadKey(assistant: "sample", thread: "one")] = "Not sent yet"
        XCTAssertNotNil(gate.switchBlocker)
        gate.choose(.prod)
        XCTAssertEqual(gate.target, .dev)
        XCTAssertNotNil(gate.store)
        XCTAssertEqual(ServiceTarget.stored(in: defaults), .dev)
    }

    // MARK: 2. Prod uses only the Prod URL and never falls back

    func testOnlyTheProdOriginIsProd() throws {
        let host = try XCTUnwrap(fixtureOrigin.host)
        XCTAssertTrue(isProd(fixtureOrigin))
        XCTAssertTrue(isProd(fixtureOrigin.appending(path: "api")))
        for other in ["http://\(host)", "https://\(host):8443", "https://owner@\(host)", "https://other.invalid", "http://127.0.0.1:47617"] {
            XCTAssertFalse(isProd(try XCTUnwrap(URL(string: other))), other)
        }
    }

    func testTheProdOriginComesOnlyFromLocalConfig() {
        // No default in the source: the test bundle's Info.plist has no TAProdHost.
        XCTAssertNil(ServiceTarget.prodOrigin())
        XCTAssertNil(ServiceTarget.prodOrigin(info: nil))
        XCTAssertNil(ServiceTarget.prodOrigin(info: [:]))
        let host = "prod.example.invalid"
        for bad in ["", "$(TA_PROD_HOST)", "https://\(host)", "\(host):8443", "\(host)/api", "user@\(host)", "localhost", "-prod.example.invalid", "prod..example.invalid",
                    "pr\u{00F8}d.example.invalid", "prod.ex\u{0430}mple.invalid"] {
            XCTAssertNil(ServiceTarget.prodOrigin(info: [ServiceTarget.prodHostKey: bad]), bad)
        }
        XCTAssertEqual(ServiceTarget.prodOrigin(info: [ServiceTarget.prodHostKey: "Prod.Example.Invalid"]), fixtureOrigin)
    }

    func testWithoutAProdHostProdIsRefusedAndDevStays() {
        let calls = Calls(), gate = makeGate(calls, prodOrigin: nil)
        gate.choose(.prod)
        XCTAssertEqual(gate.target, .dev)
        XCTAssertEqual(gate.storage.target, .dev)
        XCTAssertEqual(gate.error, ServiceTarget.prodNotConfigured)
        XCTAssertEqual(ServiceTarget.stored(in: defaults), .dev)

        ServiceTarget.prod.store(in: defaults)
        let restarted = makeGate(calls, prodOrigin: nil)
        XCTAssertEqual(restarted.target, .dev)
        XCTAssertEqual(restarted.error, ServiceTarget.prodNotConfigured)
        XCTAssertFalse(restarted.prodPaired)
        XCTAssertEqual(ServiceTarget.stored(in: defaults), .prod, "the stored choice stays for a build with a Prod host")
        XCTAssertEqual(calls.authorize, 0)
        XCTAssertTrue(ProdGatewayStub.state.withLock { $0.urls }.isEmpty)
    }

    func testA502ShowsTheErrorAndNeverReachesDev() async throws {
        ProdGatewayStub.reset(.status(502))
        ServiceTarget.prod.store(in: defaults)
        let calls = Calls(), gate = makeGate(calls)
        gate.prodLink = prodLink().absoluteString
        await gate.unlock()
        XCTAssertNil(gate.store)
        XCTAssertNil(gate.session)
        XCTAssertEqual(gate.target, .prod)
        XCTAssertEqual(gate.error, ProdFailure(status: 502, detail: nil).errorDescription)
        XCTAssertTrue(gate.error?.contains("502") == true)
        XCTAssertEqual(calls.dev, 0, "a Prod failure must not open Dev")
        let urls = ProdGatewayStub.state.withLock { $0.urls }
        XCTAssertEqual(urls.map(\.path), ["/mobile/enroll"])
        XCTAssertTrue(urls.allSatisfy(isProd))
    }

    func testATLSFailureShowsTheErrorAndNeverReachesDev() async throws {
        ProdGatewayStub.reset(.failure(.serverCertificateUntrusted))
        ServiceTarget.prod.store(in: defaults)
        let calls = Calls(), gate = makeGate(calls)
        gate.prodLink = prodLink().absoluteString
        await gate.unlock()
        XCTAssertNil(gate.store)
        XCTAssertEqual(gate.target, .prod)
        XCTAssertTrue(gate.error?.hasPrefix("Prod’s TLS connection failed") == true, gate.error ?? "no error")
        XCTAssertEqual(calls.dev, 0, "a Prod failure must not open Dev")
        let urls = ProdGatewayStub.state.withLock { $0.urls }
        XCTAssertFalse(urls.isEmpty)
        XCTAssertTrue(urls.allSatisfy(isProd))
    }

    func testAnUnreachableProdIsNamedAndNotRetriedElsewhere() async throws {
        ProdGatewayStub.reset(.failure(.cannotConnectToHost))
        let pairing = MemoryPairing()
        do {
            _ = try await stubbedSignIn(pairing, unsent: root.appending(path: "unsent"))
                .open(context: LAContext(), authority: SignInAuthority(), invite: prodInvite())
            XCTFail("an unreachable Prod must throw")
        } catch let failure as ProdFailure {
            XCTAssertEqual(failure.kind, .unreachable)
        }
        XCTAssertTrue(ProdGatewayStub.state.withLock { $0.urls }.allSatisfy(isProd))
    }

    func testAnUnpairedProdAsksForTheLinkBeforeTouchID() async {
        ServiceTarget.prod.store(in: defaults)
        let calls = Calls(), gate = makeGate(calls)
        await gate.unlock()
        XCTAssertEqual(gate.error, "Paste the pairing link from the production host to pair this Mac.")
        XCTAssertEqual(calls.authorize, 0)
        XCTAssertEqual(calls.dev, 0)
        XCTAssertTrue(ProdGatewayStub.state.withLock { $0.urls }.isEmpty)
    }

    // MARK: 3. Dev and Prod share no store path or Keychain item

    func testDevAndProdShareNoStorePathOrKeychainItem() {
        let identity = "the-same-identity"
        func places(_ storage: ServiceStorage) -> [URL] {
            let cache = storage.cache(identity: identity)
            return [cache.folder, cache.draftFolder, cache.unsentFile, storage.record(clock: .live).file,
                    storage.cacheRoot.appending(path: "TrustyConversationCache/v1")] + [storage.devUnlockKey].compactMap(\.self)
        }
        func keychainServices(_ storage: ServiceStorage) -> Set<String> {
            Set([storage.cacheService, storage.cache(identity: identity).keychainService,
                 storage.record(clock: .live).service, storage.pairing?.service].compactMap(\.self))
        }
        let dev = storage(.dev), prod = storage(.prod)
        for one in places(dev) {
            for other in places(prod) {
                let a = one.standardizedFileURL.path, b = other.standardizedFileURL.path
                XCTAssertFalse(a == b || a.hasPrefix(b + "/") || b.hasPrefix(a + "/"), "\(a) and \(b) overlap")
            }
        }
        XCTAssertTrue(keychainServices(dev).isDisjoint(with: keychainServices(prod)))
        XCTAssertNil(dev.pairing)
        XCTAssertNil(prod.devUnlockKey)
        // Not the iPhone's pairing item either.
        XCTAssertNotEqual(prod.pairing, KeychainSlot(service: LocalIdentifiers.service("mobile-pairing"), account: "paired-mac"))
    }

    func testDevKeepsTheNamesOfEarlierBuilds() {
        let caches = root.appending(path: "Caches"), support = root.appending(path: "Support")
        let dev = storage(.dev).cache(identity: "x"), earlier = ConversationCache(identity: "x", root: caches, draftRoot: support)
        XCTAssertEqual(dev.folder, earlier.folder)
        XCTAssertEqual(dev.draftFolder, earlier.draftFolder)
        XCTAssertEqual(dev.unsentFile, earlier.unsentFile)
        XCTAssertEqual(dev.keychainService, earlier.keychainService)
        XCTAssertEqual(storage(.dev).record(clock: .live).file, SignInRecord(root: caches).file)
    }

    // MARK: 4. Pairing against Prod, then signed requests

    func testPairingEnrollsAgainstProdThenSignsRequests() async throws {
        ProdGatewayStub.reset(pendingEnrolls: 1)
        let pairing = MemoryPairing()
        var statuses: [String] = []
        let opened = try await stubbedSignIn(pairing, unsent: root.appending(path: "unsent"))
            .open(context: LAContext(), authority: SignInAuthority(), invite: prodInvite()) { statuses.append($0) }
        defer { opened.session.close() }

        let saved = try XCTUnwrap(pairing.saved.withLock { $0 })
        XCTAssertTrue(isProd(saved.origin))
        XCTAssertEqual(saved.identity, ProdGatewayStub.identity)
        XCTAssertNil(saved.pendingToken)
        XCTAssertEqual(opened.owner, fixtureOrigin.absoluteString + "/" + ProdGatewayStub.identity)
        XCTAssertEqual(opened.session.base, fixtureOrigin.appending(path: "api"))
        XCTAssertEqual(statuses.first, "Approve this Mac at the production host…")

        var request = URLRequest(url: opened.session.base.appending(path: "probe"))
        request.httpMethod = "POST"
        request.httpBody = Data(#"{"words":"synthetic"}"#.utf8)
        let (_, response) = try await opened.session.transport.data(for: opened.session.signed(request))
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200)

        let state = ProdGatewayStub.state.withLock { $0 }
        XCTAssertEqual(state.paths, ["/mobile/enroll", "/mobile/enroll", "/mobile/challenge", "/mobile/session", "/api/probe"])
        XCTAssertEqual(state.key, saved.publicKey)
        XCTAssertEqual(state.sessionProofs, [true])
        XCTAssertEqual(state.probes, [ProdGatewayStub.Probe(handle: ProdGatewayStub.handle, valid: true)])
        XCTAssertTrue(state.urls.allSatisfy(isProd))
    }

    func testAPairedMacSignsInWithoutAnInvitation() async throws {
        let key = P256.Signing.PrivateKey(), publicKey = key.publicKey.x963Representation.base64EncodedString()
        ProdGatewayStub.reset(key: publicKey)
        let pairing = MemoryPairing()
        pairing.saved.withLock {
            $0 = ProdPairing(origin: fixtureOrigin, keyBlob: key.rawRepresentation, publicKey: publicKey,
                             identity: ProdGatewayStub.identity)
        }
        let opened = try await stubbedSignIn(pairing, unsent: root.appending(path: "unsent"))
            .open(context: LAContext(), authority: SignInAuthority(), invite: nil)
        defer { opened.session.close() }
        XCTAssertEqual(opened.session.challenge, ProdGatewayStub.handle)
        XCTAssertTrue(opened.session.mobileSession)
        XCTAssertEqual(ProdGatewayStub.state.withLock { $0.paths }, ["/mobile/challenge", "/mobile/session"])
    }

    func testTheGateSignsInToProdAndA401Locks() async throws {
        ServiceTarget.prod.store(in: defaults)
        let calls = Calls(), gate = makeGate(calls)
        defer { gate.lock() }
        gate.prodLink = prodLink().absoluteString
        await gate.unlock()
        XCTAssertNil(gate.error)
        XCTAssertNotNil(gate.store)
        let session = try XCTUnwrap(gate.session)
        XCTAssertTrue(isProd(session.base))
        // The gate gives its cache maker Prod's storage and the identity that Prod named.
        let cache = try XCTUnwrap(gate.store?.cache)
        let expected = storage(.prod).cache(identity: fixtureOrigin.absoluteString + "/" + ProdGatewayStub.identity)
        XCTAssertEqual(cache.keychainService, expected.keychainService)
        XCTAssertEqual(cache.folder.path, expected.folder.path)
        XCTAssertEqual(cache.draftFolder.path, expected.draftFolder.path)
        XCTAssertTrue(gate.prodPaired)
        XCTAssertEqual(gate.prodLink, "")

        ProdGatewayStub.state.withLock { $0.refuseAPI = true }
        var request = URLRequest(url: session.base.appending(path: "probe"))
        request.httpMethod = "POST"
        request.httpBody = Data("{}".utf8)
        let (_, response) = try await session.transport.data(for: session.signed(request))
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 401)
        for _ in 0..<200 where gate.store != nil { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertNil(gate.store)
        XCTAssertEqual(gate.error, SignInExpiry.refused.message)
        XCTAssertEqual(gate.target, .prod)
        XCTAssertEqual(calls.dev, 0)
        XCTAssertTrue(ProdGatewayStub.state.withLock { $0.urls }.allSatisfy(isProd))
    }

    func testASavedPairingForAnotherHostIsRefusedBeforeAnyRequest() async throws {
        let key = P256.Signing.PrivateKey()
        let elsewhere = ProdPairing(origin: try XCTUnwrap(URL(string: "https://other.invalid")), keyBlob: key.rawRepresentation,
                                    publicKey: key.publicKey.x963Representation.base64EncodedString(), identity: "elsewhere")
        let pairing = MemoryPairing()
        pairing.saved.withLock { $0 = elsewhere }
        let invitation = try prodInvite()
        for invite in [nil, invitation] as [PairingInvitation?] {
            do {
                _ = try await stubbedSignIn(pairing, unsent: root.appending(path: "unsent"))
                    .open(context: LAContext(), authority: SignInAuthority(), invite: invite)
                XCTFail("a saved pairing for another host must be refused")
            } catch let error as ChatError {
                XCTAssertEqual(error.errorDescription, "The saved Prod pairing names another host. Forget it and pair again.")
            }
        }
        XCTAssertEqual(pairing.saved.withLock { $0 }, elsewhere, "the saved pairing is not replaced")
        XCTAssertTrue(ProdGatewayStub.state.withLock { $0.urls }.isEmpty)
    }

    func testAnInvitationForAnotherHostIsRefusedBeforeAnyRequest() async throws {
        let pairing = MemoryPairing()
        let elsewhere = try PairingInvitation(prodLink(origin: "https://other.invalid"))
        do {
            _ = try await stubbedSignIn(pairing, unsent: root.appending(path: "unsent"))
                .open(context: LAContext(), authority: SignInAuthority(), invite: elsewhere)
            XCTFail("an invitation for another host must be refused")
        } catch let error as ChatError {
            XCTAssertTrue(error.errorDescription?.hasPrefix("This pairing link is not for Prod") == true)
        }
        XCTAssertNil(pairing.saved.withLock { $0 })
        XCTAssertTrue(ProdGatewayStub.state.withLock { $0.urls }.isEmpty)
    }
}
