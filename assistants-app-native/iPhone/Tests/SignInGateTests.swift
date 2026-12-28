import CryptoKit
import LocalAuthentication
import SwiftUI
import XCTest
import os
@testable import Trusty

@MainActor final class SignInGateTests: XCTestCase {
    private var authCount = 0
    private var deviceUnlocked = true
    private let time = PhoneTestClock()
    private var pair: PairedMac!

    override func setUp() async throws {
        GatewayStub.reset(time.clock)
        let invite = try PairingInvitation(URL(string: "trustypair://pair?origin=https://grace.invalid&token=abcdefghijklmnopqrstuv")!)
        pair = try PairedMac(invitation: invite, context: LAContext())
        pair.pendingToken = nil
        pair.identity = "offline-test"
    }

    private nonisolated static func configuration() -> URLSessionConfiguration {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [GatewayStub.self]
        return config
    }

    /// The app after a start, still locked.
    private func startedGate() -> PhoneGate {
        let record = pair!
        return PhoneGate(loadPair: { record }, authorize: { [weak self] _ in self?.authCount += 1 },
                         handshakeConfiguration: { Self.configuration() }, clock: time.clock,
                         deviceUnlocked: { [weak self] in self?.deviceUnlocked ?? false })
    }

    private func connectedGate() async throws -> PhoneGate {
        let gate = startedGate()
        await gate.unlock()
        XCTAssertNotNil(gate.store, gate.issue ?? "")
        XCTAssertEqual(authCount, 1)
        return gate
    }

    /// Waits until the requests that a new store sends by itself are over.
    private func settle() async throws {
        var seen = -1
        while true {
            let count = GatewayStub.state.withLock { $0.others }
            if count == seen { return }
            seen = count
            try await Task.sleep(for: .milliseconds(100))
        }
    }

    /// Seventeen equal steps of use end one minute before the cap; each is long enough for a renewal.
    private let step = (SignInWindow.cap - 60) / 17
    private func use(_ session: NativeSession, steps: Int) async throws {
        for _ in 0..<steps {
            time.advance(step)
            let status = try await probe(session)
            XCTAssertEqual(status, 200)
        }
    }

    /// A saved conversation, as a plain file: the keychain needs a signed build.
    private func savedFile() throws -> URL {
        let account = SHA256.hash(data: Data(("TA-local:47617/" + pair.origin.absoluteString + "/offline-test").utf8))
            .map { String(format: "%02x", $0) }.joined()
        let folder = URL.cachesDirectory.appending(path: "TrustyConversationCache/v1/" + account)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let file = folder.appending(path: "held")
        try Data("Held".utf8).write(to: file)
        return file
    }

    private func exists(_ file: URL) -> Bool { FileManager.default.fileExists(atPath: file.path) }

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
        let file = try savedFile()
        time.advance(7200) // So the sign-in is not in the future after the change.
        time.setWall(by: -3600)
        gate.checkExpiry()
        assertDropped(gate)
        XCTAssertEqual(gate.issue, SignInExpiry.clockBack.message)
        XCTAssertFalse(exists(file))
    }

    /// Lock after one hour; the app starts again, comes back or is unlocked thirteen hours after the sign-in.
    func testConversationsGoTwelveHoursAfterASignInThatAnEarlierLockEnded() async throws {
        let unsent = ConversationCache.unsentFile()
        defer { try? FileManager.default.removeItem(at: unsent) }
        let steps: [@MainActor (PhoneGate) async -> Void] = [{ $0.checkExpiry() }, { $0.becameActive() }, { await $0.unlock() }]
        for step in steps {
            authCount = 0
            GatewayStub.reset(time.clock)
            let gate = try await connectedGate()
            let file = try savedFile()
            try FileManager.default.createDirectory(at: unsent.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data("Held".utf8).write(to: unsent)
            time.advance(3600)
            gate.deviceLocked()
            gate.checkExpiry()
            XCTAssertTrue(exists(file), "a lock alone deletes nothing")
            time.advance(SignInWindow.cap - 3601)
            startedGate().checkExpiry()
            XCTAssertTrue(exists(file), "one second before twelve hours")
            time.advance(3601)
            let later = startedGate()
            await step(later)
            XCTAssertFalse(exists(file))
            XCTAssertTrue(exists(unsent), "the owner's own words stay")
            later.lock()
        }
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

    func testHandleIsRenewedBeforeItExpires() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        time.advance(PhoneRenewal.renewAfter - 1)
        var status = try await probe(session)
        XCTAssertEqual(status, 200)
        XCTAssertEqual(GatewayStub.state.withLock { $0.renewals }, [])
        time.advance(1)
        status = try await probe(session, body: "Hello")
        XCTAssertEqual(status, 200)
        let state = GatewayStub.state.withLock { $0 }
        XCTAssertEqual(state.renewals, [true])
        XCTAssertEqual(state.opens, 1)
        XCTAssertEqual(state.probes.map(\.handle), [GatewayStub.first, GatewayStub.renewed], "no 401 in between")
        XCTAssertTrue(state.probes.allSatisfy(\.valid))
        XCTAssertEqual(session.challenge, GatewayStub.renewed)
        XCTAssertEqual(authCount, 1)
    }

    func testTwelveHoursOfUseNeedOneOpen() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        let start = GatewayStub.state.withLock { $0.rows[GatewayStub.first]?.signedIn }
        try await use(session, steps: 17)
        let state = GatewayStub.state.withLock { $0 }
        XCTAssertEqual(state.opens, 1)
        XCTAssertEqual(state.renewals, Array(repeating: true, count: 17))
        XCTAssertEqual(state.rows[session.challenge]?.signedIn, start, "the gateway's cap still counts from the Face ID")
        XCTAssertEqual(authCount, 1)
    }

    func testRunningStreamGoesOnThroughARenewal() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        try await settle()
        let api = ChatAPI(session: session)
        let receipt = try acceptedTurn()
        let heard = Heard()
        let stream = Task { try await api.stream(receipt) { _, event in heard.text += event.text ?? "" } }
        for _ in 0..<200 where heard.text.isEmpty { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(heard.text, "before")

        time.advance(PhoneRenewal.renewAfter)
        await gate.tick()
        XCTAssertEqual(GatewayStub.state.withLock { $0.renewals }, [], "an idle app renews nothing")
        gate.store?.busy.insert(ThreadKey(assistant: "offline-test", thread: "t"))
        await gate.tick()
        XCTAssertEqual(session.challenge, GatewayStub.renewed)
        time.advance(PhoneRenewal.renewAfter - 1) // Past the first handle's own hour.
        GatewayStub.release()
        try await stream.value
        XCTAssertEqual(heard.text, "before after")
        XCTAssertEqual(GatewayStub.state.withLock { $0.opens }, 1)
    }

    func testBusyEarlyRenewalKeepsTheValidHandle() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        GatewayStub.state.withLock { $0.renewCode = 503 }
        time.advance(PhoneRenewal.renewAfter)
        for _ in 0..<2 {
            let status = try await probe(session)
            XCTAssertEqual(status, 200)
        }
        XCTAssertEqual(session.challenge, GatewayStub.first)
        XCTAssertEqual(GatewayStub.state.withLock { $0.renewals.count }, 1, "the next try waits")
        GatewayStub.state.withLock { $0.renewCode = 200 }
        time.advance(PhoneRenewal.pause)
        let status = try await probe(session)
        XCTAssertEqual(status, 200)
        XCTAssertEqual(session.challenge, GatewayStub.renewed)
        XCTAssertNotNil(gate.store)
    }

    func testUnusedHandleExpiresAndOpensInsideTheCapOnly() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        try await settle()
        time.advance(3600)
        let status = try await probe(session)
        XCTAssertEqual(status, 200)
        XCTAssertEqual(session.challenge, GatewayStub.reopened)
        XCTAssertEqual(authCount, 1)
        // Signed inside the cap and sent after it.
        let late = try session.signed(URLRequest(url: session.base.appending(path: "probe")))
        let before = GatewayStub.state.withLock { $0.challenges }
        time.advance(SignInWindow.cap - 3600)
        _ = try? await session.transport.data(for: late)
        try await waitForLock(gate)
        assertDropped(gate)
        XCTAssertEqual(gate.issue, SignInExpiry.cap.message)
        let state = GatewayStub.state.withLock { $0 }
        XCTAssertEqual([state.opens, state.challenges], [2, before], "the open does not move the app's own cap")
    }

    /// A session of its own, so the closed transport of the gate does not hide a request.
    func testNothingIsRenewedAfterTheKeyWasDropped() async throws {
        func renewal(_ gate: PhoneGate) throws -> (PhoneRenewal, NativeSession, SignInAuthority) {
            let window = try XCTUnwrap(gate.authority), signer = try XCTUnwrap(gate.session).signer
            let session = NativeSession(key: signer, base: pair.origin.appending(path: "api"), challenge: GatewayStub.first,
                                        mobile: true, configuration: Self.configuration(), authority: window)
            return (PhoneRenewal(key: signer, publicKey: pair.publicKey, identity: "offline-test", origin: pair.origin, authority: window,
                                 session: session, asked: window.uptime - PhoneRenewal.renewAfter), session, window)
        }
        let locked = try await connectedGate()
        let (after, session, _) = try renewal(locked)
        locked.lock()
        let before = GatewayStub.state.withLock { $0.challenges }
        await after.keepFresh()
        let renewed = try await after.renew(failed: session.challenge)
        XCTAssertFalse(renewed)
        XCTAssertEqual(session.challenge, GatewayStub.first) // Also keeps the session alive until here.
        XCTAssertEqual(GatewayStub.state.withLock { $0.challenges }, before)

        // The lock comes between the declined renewal and the open.
        authCount = 0
        GatewayStub.reset(time.clock)
        let gate = try await connectedGate()
        let (during, other, window) = try renewal(gate)
        GatewayStub.state.withLock { $0.rows = [:]; $0.onRenew = { window.end() } }
        let opened = try await during.renew(failed: other.challenge)
        XCTAssertFalse(opened)
        XCTAssertEqual(other.challenge, GatewayStub.first)
        XCTAssertEqual(GatewayStub.state.withLock { [$0.renewals.count, $0.opens] }, [1, 1])
    }

    func testNothingIsRenewedWhileAway() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        try await settle()
        time.advance(PhoneRenewal.renewAfter)
        gate.enteredBackground()
        let status = try await probe(session)
        XCTAssertEqual(status, 200)
        GatewayStub.state.withLock { $0.rows = [:] }
        let before = GatewayStub.state.withLock { $0.challenges }
        do { _ = try await probe(session); XCTFail("must fail") } catch { XCTAssertTrue(error is ChatError) }
        XCTAssertEqual(GatewayStub.state.withLock { $0.challenges }, before)
        XCTAssertEqual(session.challenge, GatewayStub.first)
        XCTAssertNotNil(gate.store, "the window stays as it was")
        gate.becameActive()
        let back = try await probe(session)
        XCTAssertEqual(back, 200)
        XCTAssertEqual(authCount, 1)
    }

    /// The Mac has the turn, but is too busy to renew the session for its stream: once, then for good.
    func testBusyRenewalOpensTheStreamAgain() async throws {
        let gate = try await connectedGate()
        let api = ChatAPI(session: try XCTUnwrap(gate.session), streamPauses: [.milliseconds(5), .milliseconds(5)])
        try await settle()
        let receipt = try acceptedTurn()
        GatewayStub.state.withLock {
            $0.rows = [:]
            $0.renewCode = 503
            $0.onRenew = { GatewayStub.state.withLock { $0.renewCode = 200 } }
        }
        let heard = Heard()
        let stream = Task { try await api.stream(receipt) { _, event in heard.text += event.text ?? "" } }
        for _ in 0..<200 where heard.text.isEmpty { try await Task.sleep(for: .milliseconds(5)) }
        GatewayStub.release()
        try await stream.value
        XCTAssertEqual(heard.text, "before after")
        XCTAssertEqual(GatewayStub.state.withLock { $0.renewals.count }, 2)

        GatewayStub.state.withLock { $0.rows = [:]; $0.renewCode = 503; $0.onRenew = nil }
        do { try await api.stream(receipt) { _, _ in }; XCTFail("must fail") } catch { XCTAssertTrue(error is UnopenedStream) }
        XCTAssertEqual(GatewayStub.state.withLock { $0.renewals.count }, 5, "three tries")
        XCTAssertNotNil(gate.store)
    }

    @MainActor private final class Heard { var text = "" }

    private func acceptedTurn() throws -> ChatAPI.Receipt {
        let json = #"{"turn_id":"held","thread":{"id":"t","assistant":"offline-test","name":"Test","project":"Inbox"}}"#
        return try JSONDecoder().decode(ChatAPI.Receipt.self, from: Data(json.utf8))
    }

    func testRequestsAtTheSameTimeShareOneRenewal() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        time.advance(PhoneRenewal.renewAfter)
        async let one = probe(session)
        async let two = probe(session)
        let codes = try await [one, two]
        XCTAssertEqual(codes, [200, 200])
        XCTAssertEqual(GatewayStub.state.withLock { $0.renewals }, [true])
    }

    func testUnknownHandleOpensOnce() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        GatewayStub.state.withLock { $0.rows = [:] } // The gateway restarted.
        let status = try await probe(session, body: "Hello")
        XCTAssertEqual(status, 200)
        let state = GatewayStub.state.withLock { $0 }
        XCTAssertEqual(state.renewals, [true])
        XCTAssertEqual(state.probes.map(\.handle), [GatewayStub.first, GatewayStub.reopened], "accepted once")
        XCTAssertTrue(state.probes.allSatisfy(\.valid))
        XCTAssertEqual(session.challenge, GatewayStub.reopened)
        XCTAssertEqual(GatewayStub.state.withLock { $0.opens }, 2)
        XCTAssertEqual(authCount, 1)
    }

    func testSecondUnauthorizedLocks() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        GatewayStub.state.withLock { $0.refuseAll = true }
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
            GatewayStub.reset(time.clock)
            let gate = try await connectedGate()
            let session = try XCTUnwrap(gate.session)
            GatewayStub.state.withLock { $0.rows = [:]; change(&$0) }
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
        GatewayStub.state.withLock { $0.rows = [:]; $0.renewCode = 503 }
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
        try await use(session, steps: 16)
        let handle = session.challenge
        GatewayStub.state.withLock { $0.onRenew = { time.advance(120) } }
        time.advance(step)
        let status = try? await probe(session) // 401, or cancelled by the lock.
        XCTAssertNotEqual(status, 200)
        XCTAssertEqual(GatewayStub.state.withLock { $0.renewals.count }, 17)
        XCTAssertEqual(session.challenge, handle)
        try await waitForLock(gate)
        assertDropped(gate)
        XCTAssertEqual(gate.issue, SignInExpiry.cap.message)
    }

    func testRenewAtElevenFiftyNineStillDiesAtTwelve() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        try await use(session, steps: 16)
        let handle = session.challenge
        try await use(session, steps: 1)
        XCTAssertNotEqual(session.challenge, handle)
        time.advance(61) // One more than is left, because the steps are not whole seconds.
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
