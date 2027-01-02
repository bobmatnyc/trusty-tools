import CryptoKit
import Foundation
import Security
import XCTest
import os
@testable import TrustyDesktop

/// A clock the test moves by hand; `continuous` and `wall` move apart to fake a clock change.
private final class FakeSignInClock: Sendable {
    private let state = OSAllocatedUnfairLock(initialState: (continuous: 1000.0, wall: Date(timeIntervalSince1970: 2_000_000_000)))
    var clock: SignInClock {
        SignInClock(continuous: { self.state.withLock { $0.continuous } }, wall: { self.state.withLock { $0.wall } })
    }
    /// Time passes: both arms move.
    func advance(_ seconds: TimeInterval) {
        state.withLock { $0.continuous += seconds; $0.wall += seconds }
    }
    /// The wall clock is set; the continuous clock does not move.
    func setWall(by seconds: TimeInterval) {
        state.withLock { $0.wall += seconds }
    }
}

/// Answers 401 for a handle in `rejected`, 200 otherwise.
private final class HandleStub: URLProtocol, @unchecked Sendable {
    static let rejected = OSAllocatedUnfairLock<Set<String>>(initialState: [])
    static let seen = OSAllocatedUnfairLock<[String]>(initialState: [])
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let handle = request.value(forHTTPHeaderField: "X-TA-Session") ?? ""
        Self.seen.withLock { $0.append(handle) }
        let code = Self.rejected.withLock { $0.contains(handle) } ? 401 : 200
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: nil, headerFields: nil)!,
                            cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data("{}".utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

/// Notes the path of every request that reaches it and answers 200.
private final class PathLog: URLProtocol, @unchecked Sendable {
    static let paths = OSAllocatedUnfairLock<[String]>(initialState: [])
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        Self.paths.withLock { $0.append(request.url?.path ?? "") }
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!,
                            cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data("{}".utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

final class SignInWindowTests: XCTestCase {
    func testCapTripsAtTwelveHoursEvenAfterActivityAtElevenFiftyNine() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        time.advance(SignInWindow.cap - 60)
        XCTAssertNil(authority.check()) // A renewal or a request at 11:59.
        time.advance(59)
        XCTAssertNil(authority.check())
        time.advance(1)
        XCTAssertEqual(authority.check(), .cap)
        XCTAssertFalse(authority.isOpen)
    }

    func testClockSetBackLocksAndCapStillTripsOnContinuousArm() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        time.advance(2 * 3600)
        time.setWall(by: -3600)
        XCTAssertEqual(authority.check(), .clockBack)

        // A change inside the tolerance does not lock, and the cap still trips on the continuous arm.
        let small = FakeSignInClock()
        let window = SignInAuthority(clock: small.clock)
        small.setWall(by: -(SignInWindow.wallTolerance - 1))
        small.advance(SignInWindow.cap - 1)
        XCTAssertNil(window.check())
        small.advance(1)
        XCTAssertEqual(window.check(), .cap)
    }

    /// Each step is inside the tolerance; only the comparison with the stamp sees their sum.
    func testSmallStepsBackAddUp() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        for _ in 0..<2 {
            time.advance(60)
            time.setWall(by: -50)
            XCTAssertNil(authority.check())
        }
        time.advance(60)
        time.setWall(by: -50)
        XCTAssertEqual(authority.check(), .clockBack)
    }

    func testWallClockSetForwardTripsEarly() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        time.setWall(by: SignInWindow.cap)
        XCTAssertEqual(authority.check(), .cap)
    }

    func testUnreadableClockRefuses() {
        let start = SignInWindow.Reading(continuous: 10, wall: Date(timeIntervalSince1970: 1_000))
        for now in [SignInWindow.Reading(continuous: .nan, wall: start.wall),
                    SignInWindow.Reading(continuous: 11, wall: Date(timeIntervalSince1970: .nan)),
                    SignInWindow.Reading(continuous: 9, wall: start.wall)] {
            var window = SignInWindow(signedIn: start)
            XCTAssertNotNil(window.check(now))
        }
    }

    func testAwayLockAfterFiveMinutesWithNoTimer() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        authority.enteredBackground()
        time.advance(SignInWindow.away)
        XCTAssertEqual(authority.becameActive(), .away)
        XCTAssertFalse(authority.isOpen)
    }

    func testGraceSurvivesQuickBackgroundAndRestartsAwayOnNextTrip() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        for _ in 0..<2 {
            authority.enteredBackground()
            time.advance(SignInWindow.away - 1)
            XCTAssertNil(authority.becameActive())
            time.advance(60)
        }
        XCTAssertTrue(authority.isOpen)
    }

    func testRunningTurnDoesNotResetAwayStamp() {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        authority.enteredBackground()
        for _ in 0..<4 {
            time.advance(60)
            XCTAssertNil(authority.check()) // The turn goes on signing in the background,
            authority.enteredBackground() // and a repeated notice keeps the first stamp.
        }
        time.advance(60)
        XCTAssertEqual(authority.check(), .away)
    }

    /// A lock alone sets the stamp, a lock after a move to the background keeps the first one.
    func testADeviceLockSignsNothingAndKeepsTheFirstStamp() throws {
        for background in [false, true] {
            let time = FakeSignInClock()
            let authority = SignInAuthority(clock: time.clock)
            if background { authority.enteredBackground() } else { authority.deviceLocked() }
            time.advance(100)
            authority.deviceLocked()
            XCTAssertThrowsError(try authority.signing { XCTFail("signed") }) { XCTAssertFalse($0 is SignInExpiry) }
            XCTAssertTrue(authority.isOpen)
            time.advance(SignInWindow.away - 101)
            XCTAssertNil(authority.becameActive())
            XCTAssertNoThrow(try authority.signing {})
            authority.deviceLocked()
            time.advance(SignInWindow.away)
            XCTAssertEqual(authority.becameActive(), .away)
        }
    }

    func testSigningRefusedAndHandlerCalledOnceAfterCap() throws {
        let time = FakeSignInClock()
        let authority = SignInAuthority(clock: time.clock)
        let calls = OSAllocatedUnfairLock<[SignInExpiry]>(initialState: [])
        authority.onExpiry { reason in calls.withLock { $0.append(reason) } }
        let session = NativeSession(port: 1, signer: .init(), challenge: "cap", process: Process(),
                                    input: Pipe().fileHandleForWriting, authority: authority)
        defer { session.close() }
        let request = URLRequest(url: session.base.appending(path: "assistants"))
        XCTAssertNotNil(try session.signed(request).value(forHTTPHeaderField: "X-TA-Signature"))
        time.advance(SignInWindow.cap)
        for _ in 0..<2 {
            XCTAssertThrowsError(try session.signed(request)) { XCTAssertEqual($0 as? SignInExpiry, .cap) }
        }
        XCTAssertEqual(calls.withLock { $0 }, [.cap])
    }
}

final class SessionRecoveryTests: XCTestCase {
    private final class Box: Sendable {
        let handle = OSAllocatedUnfairLock(initialState: "old")
        let renewals = OSAllocatedUnfairLock(initialState: 0)
        let refusals = OSAllocatedUnfairLock(initialState: 0)
    }

    private func transport(_ box: Box, renewTo next: String, accepts: Bool = true) -> SessionTransport {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [HandleStub.self]
        let transport = SessionTransport(configuration: config)
        transport.recover(with: .init(
            handle: { box.handle.withLock { $0 } },
            resign: { request in
                var request = request
                request.setValue(box.handle.withLock { $0 }, forHTTPHeaderField: "X-TA-Session")
                return request
            },
            renew: { _ in
                box.renewals.withLock { $0 += 1 }
                if accepts { box.handle.withLock { $0 = next } }
                return accepts
            },
            refuse: { box.refusals.withLock { $0 += 1 } }))
        return transport
    }

    private func request(_ handle: String) -> URLRequest {
        var request = URLRequest(url: URL(string: "http://127.0.0.1:1/api/assistants")!)
        request.setValue(handle, forHTTPHeaderField: "X-TA-Session")
        return request
    }

    /// The handles sent, the renewals and the refusals of one request that is signed with "old".
    private func run(rejected: Set<String>, accepts: Bool = true) async throws -> (code: Int?, seen: [String], renewals: Int, refusals: Int) {
        HandleStub.rejected.withLock { $0 = rejected }
        HandleStub.seen.withLock { $0 = [] }
        let box = Box()
        let (_, response) = try await transport(box, renewTo: "new", accepts: accepts).data(for: request("old"))
        return ((response as? HTTPURLResponse)?.statusCode, HandleStub.seen.withLock { $0 },
                box.renewals.withLock { $0 }, box.refusals.withLock { $0 })
    }

    func testUnauthorizedIsRetriedOnceAndNeverMore() async throws {
        let renewed = try await run(rejected: ["old"])
        XCTAssertEqual(renewed.code, 200)
        XCTAssertEqual(renewed.seen, ["old", "new"])
        XCTAssertEqual([renewed.renewals, renewed.refusals], [1, 0])

        let twice = try await run(rejected: ["old", "new"])
        XCTAssertEqual(twice.code, 401)
        XCTAssertEqual(twice.seen, ["old", "new"], "one retry, no second renewal")
        XCTAssertEqual([twice.renewals, twice.refusals], [1, 1])

        let declined = try await run(rejected: ["old"], accepts: false)
        XCTAssertEqual(declined.code, 401)
        XCTAssertEqual(declined.seen, ["old"], "no retry without a new handle")
        XCTAssertEqual([declined.renewals, declined.refusals], [1, 1])
    }

    func testRequestSignedBeforeRenewalIsSentWithCurrentHandle() async throws {
        HandleStub.rejected.withLock { $0 = [] }
        HandleStub.seen.withLock { $0 = [] }
        let box = Box()
        let client = transport(box, renewTo: "unused")
        box.handle.withLock { $0 = "renewed" } // Another request renewed in between.
        let (_, response) = try await client.bytes(for: request("old"))
        XCTAssertEqual((response as? HTTPURLResponse)?.statusCode, 200)
        XCTAssertEqual(HandleStub.seen.withLock { $0 }, ["renewed"])
        XCTAssertEqual(box.renewals.withLock { $0 }, 0)
    }
}

final class SignInRecordTests: XCTestCase {
    private let time = FakeSignInClock()
    private let root = URL.temporaryDirectory.appending(path: UUID().uuidString)
    private let thread = ThreadKey(assistant: "sample", thread: "t")
    private let secret = SymmetricKey(size: .bits256)
    private let keychain = FakeKeychain()
    private var record: SignInRecord { SignInRecord(clock: time.clock, root: root, discardSaved: keychain.discardSaved) }
    private var cache: ConversationCache { ConversationCache(identity: "sample", root: root, key: secret, draftRoot: root) }

    override func tearDown() { try? FileManager.default.removeItem(at: root) }

    private func save() async { await cache.save(["Held"], thread: thread, version: 1) }
    private func saved() async -> [String]? { await cache.read([String].self, thread: thread) }

    func testSavedConversationsNeedAFreshSignIn() async throws {
        let now = time.clock.wall().timeIntervalSince1970
        let cases: [(name: String, time: String?, kept: Bool)] = [
            ("fresh", String(now), true), ("just inside", String(now - SignInWindow.cap + 1), true),
            ("twelve hours", String(now - SignInWindow.cap), false), ("missing", nil, false),
            ("unreadable", "Held", false), ("not a number", "nan", false), ("future", String(now + 1), false),
        ]
        let file = root.appending(path: "TrustyConversationCache/signed-in")
        for item in cases {
            await save()
            try? FileManager.default.removeItem(at: file)
            if let time = item.time { try Data(time.utf8).write(to: file) }
            record.discardIfStale()
            let rows = await saved()
            XCTAssertEqual(rows != nil, item.kept, item.name)
            XCTAssertEqual(keychain.take(), item.kept ? [] : [FakeKeychain.transcripts(of: "sample")], item.name)
        }
    }

    /// The build before #13125 kept one key for conversations and drafts, as `key` does here, and no sign-in time.
    func testConversationsOfTheOlderBuildAreDeletedOnce() async throws {
        let words = ConversationCache.Unsent(key: thread, text: "Held")
        await save()
        try await cache.keepUnsent(words)
        try await cache.writeWorkspaceDraft(Data("Held".utf8), scope: "sample", revision: 1)
        record.discardIfStale()
        var rows = await saved()
        XCTAssertNil(rows)
        XCTAssertEqual(keychain.take(), [FakeKeychain.transcripts(of: "sample")], "the drafts key stays")
        let unsent = try await cache.readUnsent()
        XCTAssertEqual(unsent, words)
        let draft = try await cache.readWorkspaceDraft("sample")
        XCTAssertEqual(draft, Data("Held".utf8))

        record.signedIn()
        await save()
        record.discardIfStale()
        rows = await saved()
        XCTAssertEqual(rows, ["Held"], "the next start keeps them")
        XCTAssertEqual(keychain.take(), [])
    }

    func testASignInDoesNotHideTheAgeOfOldConversations() async {
        record.signedIn()
        await save()
        time.advance(SignInWindow.cap)
        record.signedIn()
        let rows = await saved()
        XCTAssertNil(rows)
        XCTAssertEqual(keychain.take(), [FakeKeychain.transcripts(of: "sample")])
    }

    func testEveryIdentityLosesItsKeyAndFilesAlsoWhenTheKeychainRefuses() async {
        let refusing = FakeKeychain(refuses: true)
        let other = ConversationCache(identity: "other", root: root, key: secret, draftRoot: root)
        await save()
        await other.save(["Held"], thread: thread, version: 1)
        SignInRecord(clock: time.clock, root: root, discardSaved: refusing.discardSaved).discard()
        XCTAssertEqual(refusing.take().sorted(), ["sample", "other"].map { FakeKeychain.transcripts(of: $0) }.sorted())
        let rows = await saved(), others = await other.read([String].self, thread: thread)
        XCTAssertNil(rows)
        XCTAssertNil(others)
    }
}

@MainActor final class MacSessionCapTests: XCTestCase {
    private let keychain = FakeKeychain()

    private func session(_ time: FakeSignInClock) -> NativeSession {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [HandleStub.self]
        return NativeSession(port: 1, signer: .init(), challenge: "mac", process: Process(), input: Pipe().fileHandleForWriting,
                             configuration: config, authority: SignInAuthority(clock: time.clock))
    }

    /// Both services keep their files under `root` and no Prod pairing, so a gate keeps its hands off this Mac's own
    /// saved conversations. `info` names the Keychain services; the default is the production names.
    private func rooted(_ root: URL, prodOrigin: URL? = nil,
                        info: [String: Any]? = Bundle.main.infoDictionary) -> ServiceConnect {
        ServiceConnect(storage: { ServiceStorage($0, caches: root, support: root, info: info) }, prodOrigin: prodOrigin,
                       prod: { storage, origin in ProdSignIn(origin: origin, store: .unavailable, unsentFile: storage.unsentFile) })
    }

    private func record(_ time: FakeSignInClock, in root: URL) -> SignInRecord {
        SignInRecord(clock: time.clock, root: root, discardSaved: keychain.discardSaved)
    }

    /// A gate that keeps its hands off this Mac's own saved conversations and Keychain.
    private func macGate(_ time: FakeSignInClock, in root: URL) -> SessionGate {
        SessionGate(clock: time.clock, record: record(time, in: root), connect: rooted(root),
                    cache: { _, _ in preconditionFailure("no owner here") })
    }

    /// The Keychain service of `target`'s conversation keys in this build, as the app resolves it.
    private func productionService(_ target: ServiceTarget) -> String {
        ServiceStorage(target, caches: URL.temporaryDirectory, support: URL.temporaryDirectory).cacheService
    }

    /// Reads only: whether a transcript key of `account` exists under `target`'s production service.
    private func productionKeyStatus(_ target: ServiceTarget, account: String) -> OSStatus {
        SecItemCopyMatching([kSecClass as String: kSecClassGenericPassword,
                             kSecAttrService as String: productionService(target),
                             kSecAttrAccount as String: account + "/transcripts"] as CFDictionary, nil)
    }

    /// The service not chosen has no session, but its saved conversations and their key still go twelve hours after
    /// its own sign-in, locked or not; the chosen service keeps a fresh one (#14728). Needs the Keychain (#13218).
    func testTheCapAlsoDeletesTheOtherServicesConversations() async throws {
        _ = try await capAcrossServices()
    }

    /// Why: a crashed run must not leave test keys under the names resolved from the test process's bundle
    /// (the neutral default under `swift test`) (#13499).
    /// What: runs the cap scenario, then reads, never deletes, the production services for the accounts it used.
    func testTheCapTestLeavesNothingUnderTheProductionServiceNames() async throws {
        let account = try await capAcrossServices()
        for target in ServiceTarget.allCases {
            XCTAssertEqual(productionKeyStatus(target, account: account), errSecItemNotFound, "\(target)")
        }
    }

    /// Runs the cap across both services and returns the Keychain account it used.
    private func capAcrossServices() async throws -> String {
        let time = FakeSignInClock(), root = URL.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let suite = "cap-other-service-" + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        // #13499: test-only Keychain service, never the production name
        let testOnly = "tests." + UUID().uuidString
        let info: [String: Any] = ["TAServiceIDPrefix": LocalIdentifiers.service(testOnly)]
        let connect = rooted(root, prodOrigin: URL(string: "https://prod.example.invalid"), info: info)
        let production = ServiceTarget.allCases.map(productionService)
        for target in ServiceTarget.allCases {
            let service = connect.storage(target).cacheService
            // Throws, so nothing below writes or deletes a Keychain item under another name.
            guard service.contains(".\(testOnly)."), !production.contains(service) else {
                XCTFail("\(target) resolved \(service), not a test-only name")
                throw CancellationError()
            }
        }
        let account = "cap-" + UUID().uuidString
        func storage(_ target: ServiceTarget) -> ServiceStorage { connect.storage(target) }
        func file(_ target: ServiceTarget) -> URL {
            storage(target).cacheRoot.appending(path: "TrustyConversationCache/v1/\(account)/index")
        }
        func key(_ target: ServiceTarget) -> [String: Any] {
            [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: storage(target).cacheService,
             kSecAttrAccount as String: account + "/transcripts"]
        }
        defer { for target in ServiceTarget.allCases { SecItemDelete(key(target) as CFDictionary) } }
        func save(_ target: ServiceTarget) throws {
            try FileManager.default.createDirectory(at: file(target).deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data("Held".utf8).write(to: file(target))
            SecItemDelete(key(target) as CFDictionary)
            let added = SecItemAdd(key(target).merging([kSecValueData as String: Data(count: 32)]) { $1 } as CFDictionary, nil)
            XCTAssertEqual(added, errSecSuccess, "the transcript key of \(target)")
            XCTAssertEqual(productionKeyStatus(target, account: account), errSecItemNotFound, "written under the production name")
        }
        func kept(_ target: ServiceTarget) -> Bool {
            let hasFile = FileManager.default.fileExists(atPath: file(target).path)
            let hasKey = SecItemCopyMatching(key(target) as CFDictionary, nil) == errSecSuccess
            XCTAssertEqual(hasFile, hasKey, "the files and the key of \(target) go together")
            return hasFile && hasKey
        }
        func gate(on target: ServiceTarget) -> SessionGate {
            target.store(in: defaults)
            return SessionGate(clock: time.clock, model: nil, defaults: defaults, connect: connect,
                               cache: { _, _ in preconditionFailure("no owner here") })
        }

        // On Dev, locked: Prod's sign-in is twelve hours old.
        storage(.prod).record(clock: time.clock).signedIn()
        try save(.prod)
        time.advance(SignInWindow.cap)
        storage(.dev).record(clock: time.clock).signedIn()
        try save(.dev)
        let dev = gate(on: .dev)
        XCTAssertEqual(dev.target, .dev)
        dev.checkExpiry()
        XCTAssertFalse(kept(.prod), "Prod's old conversations go while the app is on Dev")
        XCTAssertTrue(kept(.dev))

        // On Prod, locked: now Dev's sign-in is twelve hours old.
        time.advance(SignInWindow.cap)
        storage(.prod).record(clock: time.clock).signedIn()
        try save(.prod)
        let prod = gate(on: .prod)
        XCTAssertEqual(prod.target, .prod)
        prod.checkExpiry()
        XCTAssertFalse(kept(.dev), "Dev's old conversations go while the app is on Prod")
        XCTAssertTrue(kept(.prod))

        // On Dev with an open session: the session stays and Prod's old conversations go.
        time.advance(SignInWindow.cap)
        storage(.dev).record(clock: time.clock).signedIn()
        try save(.dev)
        let open = gate(on: .dev)
        open.start(session(time), owner: nil)
        defer { open.lock() }
        open.checkExpiry()
        XCTAssertNotNil(open.store)
        XCTAssertFalse(kept(.prod), "Prod's old conversations go while Dev is unlocked")
        XCTAssertTrue(kept(.dev))
        return account
    }

    func testMacDeletesSavedConversationsWhileLocked() async throws {
        let time = FakeSignInClock(), root = URL.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let file = root.appending(path: "TrustyConversationCache/v1/sample/index")
        func save() throws {
            try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data("Held".utf8).write(to: file)
        }
        record(time, in: root).signedIn()
        try save()
        time.advance(3600)
        macGate(time, in: root).checkExpiry()
        XCTAssertTrue(FileManager.default.fileExists(atPath: file.path))
        XCTAssertEqual(keychain.take(), [])
        time.advance(SignInWindow.cap)
        macGate(time, in: root).checkExpiry()
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        XCTAssertEqual(keychain.take(), ["sample/transcripts"], "the key of the folder that was found")

        // An open window whose clock is set back deletes at once.
        record(time, in: root).signedIn()
        try save()
        let open = macGate(time, in: root)
        open.start(session(time), owner: nil)
        time.advance(7200)
        time.setWall(by: -3600)
        open.checkExpiry()
        XCTAssertNil(open.store)
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        XCTAssertEqual(keychain.take(), ["sample/transcripts"], "the key of the folder that was found")
    }

    func testMacSessionGateLocksAtCap() async throws {
        let time = FakeSignInClock(), root = URL.temporaryDirectory.appending(path: UUID().uuidString)
        let gate = macGate(time, in: root)
        gate.start(session(time), owner: nil)
        time.advance(SignInWindow.cap - 1)
        gate.checkExpiry()
        XCTAssertNotNil(gate.store)
        time.advance(1)
        gate.checkExpiry()
        XCTAssertNil(gate.store)
        XCTAssertNil(gate.session)
        XCTAssertEqual(gate.error, SignInExpiry.cap.message)

        // With no timer, the signature itself trips the cap and the gate locks.
        let later = FakeSignInClock()
        let signing = session(later)
        gate.start(signing, owner: nil)
        later.advance(SignInWindow.cap)
        XCTAssertThrowsError(try signing.signed(URLRequest(url: signing.base.appending(path: "assistants"))))
        for _ in 0..<100 where gate.store != nil { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertNil(gate.store)
        XCTAssertNil(gate.session)
    }

    /// Why: the console has no lock state, so a locked app must hold no owner gateway and send no yes (#12975).
    /// What: after each lock trigger the stand-in gateway process has ended, the gate holds no session or store,
    /// the old session signs nothing, and a yes on its `ChatAPI` reaches no gateway.
    func testEachLockEndsTheGatewayAndSendsNoYes() async throws {
        let thread = ThreadKey(assistant: "sample", thread: "t")
        let turnPath = "/api/assistants/sample/chat/turn"
        let triggers: [(name: String, lock: @MainActor (SessionGate, FakeSignInClock, ChatAPI) async -> Void)] = [
            // SessionView calls `lock()` for each of these three notices.
            ("sleep", { gate, _, _ in gate.lock() }),
            ("user switch", { gate, _, _ in gate.lock() }),
            ("screen lock", { gate, _, _ in gate.lock() }),
            ("cap at the timer", { gate, time, _ in
                time.advance(SignInWindow.cap)
                gate.checkExpiry()
            }),
            ("cap at the signature", { _, time, api in
                time.advance(SignInWindow.cap)
                _ = try? await api.submit("yes", to: thread)
            }),
        ]
        let root = URL.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        for trigger in triggers {
            let time = FakeSignInClock()
            // A stand-in for gateway.py that ignores its input, so only `terminate` ends it.
            let gateway = Process()
            gateway.executableURL = URL(fileURLWithPath: "/bin/sleep")
            gateway.arguments = ["600"]
            let input = Pipe()
            gateway.standardInput = input
            try gateway.run()
            defer { if gateway.isRunning { gateway.terminate() } }
            let config = URLSessionConfiguration.ephemeral
            config.protocolClasses = [PathLog.self]
            let session = NativeSession(port: 1, signer: .init(), challenge: "mac", process: gateway, input: input.fileHandleForWriting,
                                        configuration: config, authority: SignInAuthority(clock: time.clock))
            let gate = macGate(time, in: root)
            gate.start(session, owner: nil)
            let api = ChatAPI(session: session)
            PathLog.paths.withLock { $0 = [] }
            _ = try? await api.submit("yes", to: thread) // "{}" is no receipt, but the turn went out.
            XCTAssertEqual(PathLog.paths.withLock { $0 }, [turnPath], "\(trigger.name): the log sees a yes before the lock")
            PathLog.paths.withLock { $0 = [] }

            await trigger.lock(gate, time, api)
            for _ in 0..<200 where gate.store != nil || gateway.isRunning { try await Task.sleep(for: .milliseconds(5)) }
            XCTAssertNil(gate.session, trigger.name)
            XCTAssertNil(gate.store, trigger.name)
            XCTAssertFalse(gateway.isRunning, "\(trigger.name): the gateway still runs after the lock")
            XCTAssertThrowsError(try session.signed(URLRequest(url: session.base.appending(path: "assistants"))), trigger.name)
            do {
                _ = try await api.submit("yes", to: thread)
                XCTFail("\(trigger.name): a yes was sent after the lock")
            } catch {}
            XCTAssertEqual(PathLog.paths.withLock { $0 }, [], "\(trigger.name): a request reached the gateway after the lock")
        }
    }
}
