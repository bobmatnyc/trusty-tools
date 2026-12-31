import SwiftUI
import XCTest
import os
@testable import Trusty

/// Why: a device lock with the app open follows the five-minute rule of the background (#13125).
/// What: the gate and its session during a lock, and the views that hear the notice. When iOS sends the notices needs
/// a real device.
/// Test: this file.
@MainActor final class DeviceLockTests: SignInGateCase {
    private static let lockNotice = UIApplication.protectedDataWillBecomeUnavailableNotification
    private static let returnNotice = UIApplication.didBecomeActiveNotification
    private var window: UIWindow?

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
    }

    // MARK: The gate

    /// The state is accepted only while the app is away with a time stamp.
    func testAnUnknownLockStateDropsEverything() async throws {
        let steps: [@MainActor (PhoneGate) -> Void] = [
            { $0.enteredBackground() }, { $0.becameActive() }, { $0.checkExpiry() },
            { $0.deviceLocked(); $0.checkExpiry(); XCTAssertNotNil($0.store); $0.becameActive() },
        ]
        for step in steps {
            authCount = 0
            deviceUnlocked = true
            let gate = try await connectedGate()
            deviceUnlocked = false
            step(gate)
            assertDropped(gate)
        }
    }

    /// With and without the notice of the background before it, and with the timer running during the lock.
    func testADeviceLockKeepsTheSignInForFiveMinutes() async throws {
        for (background, whole) in [(false, false), (true, false), (false, true), (true, true)] {
            authCount = 0
            GatewayStub.reset(time.clock)
            let gate = try await connectedGate()
            let store = try XCTUnwrap(gate.store), session = try XCTUnwrap(gate.session)
            if background { gate.enteredBackground() } else { gate.deviceLocked() }
            deviceUnlocked = false
            time.advance(60)
            gate.deviceLocked() // A second notice moves no time stamp.
            time.advance(60)
            await gate.tick()
            XCTAssertTrue(gate.store === store, "the timer keeps the session")
            time.advance(SignInWindow.away - (whole ? 120 : 121))
            deviceUnlocked = true
            gate.checkExpiry() // Before the app is active.
            if whole {
                assertDropped(gate)
                XCTAssertEqual(gate.issue, SignInExpiry.away.message)
                continue
            }
            gate.becameActive()
            await gate.unlock()
            XCTAssertTrue(gate.store === store)
            XCTAssertEqual(store.reading.count, 1, "the thread is read again")
            XCTAssertEqual(authCount, 1)
            let status = try await probe(session)
            XCTAssertEqual(status, 200)
        }
    }

    func testNothingIsSignedOrSentWhileTheDeviceIsLocked() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        try await settle()
        let api = ChatAPI(session: session)
        let receipt = try acceptedTurn()
        let heard = Heard()
        let stream = Task { try await api.stream(receipt) { _, event in heard.text += event.text ?? "" } }
        for _ in 0..<200 where heard.text.isEmpty { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(heard.text, "before")
        time.advance(PhoneRenewal.renewAfter) // A renewal is due.
        let request = URLRequest(url: session.base.appending(path: "probe"))
        let signed = try session.signed(request)
        let before = GatewayStub.state.withLock { $0.challenges }

        gate.deviceLocked()
        do { try await stream.value; XCTFail("the stream must end") } catch { XCTAssertEqual((error as? URLError)?.code, .cancelled) }
        XCTAssertThrowsError(try session.signed(request)) { XCTAssertFalse($0 is SignInExpiry) }
        do { _ = try await session.transport.data(for: signed); XCTFail("refused") }
        catch { XCTAssertEqual((error as? URLError)?.code, .cancelled) }
        do { _ = try await session.transport.bytes(for: signed); XCTFail("refused") }
        catch { XCTAssertEqual((error as? URLError)?.code, .cancelled) }
        await session.transport.keepFresh()
        let locked = GatewayStub.state.withLock { $0 }
        XCTAssertEqual([locked.challenges, locked.renewals.count, locked.probes.count], [before, 0, 0])
        XCTAssertNotNil(gate.store)

        gate.becameActive()
        let status = try await probe(session)
        XCTAssertEqual(status, 200)
        XCTAssertEqual(GatewayStub.state.withLock { $0.renewals }, [true], "the renewal comes after the return")
    }

    /// The first request of such a turn does not go through the session's transport. This address is never asked.
    func testADeviceTurnStartsNoRequestWhileTheDeviceIsLocked() async throws {
        let gate = try await connectedGate()
        let api = ChatAPI(session: try XCTUnwrap(gate.session))
        let turn = #"{"turn_id":"held","model_id":"us.anthropic.claude-sonnet-4-6","expires_at":"2099-01-01T00:00:00Z","#
            + #""thread":{"id":"t","assistant":"offline-test","name":"Test","project":"Inbox"}}"#
        let receipt = try JSONDecoder().decode(ChatAPI.Receipt.self, from: Data(turn.utf8))
        let request = #"{"url":"https://fixture.invalid/","headers":{},"body":"e30="}"#
        let first = try JSONDecoder().decode(DeviceBedrockRequest.self, from: Data(request.utf8))
        gate.deviceLocked()
        do { try await api.runDeviceTurn(receipt, first: first) { _, _ in }; XCTFail("refused") }
        catch { XCTAssertEqual(error.localizedDescription, "Unlock this device to continue.") }
    }

    /// The lock comes between the declined renewal and the open.
    func testADeviceLockDuringARenewalKeepsTheSession() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session), authority = try XCTUnwrap(gate.authority)
        GatewayStub.state.withLock { $0.rows = [:]; $0.onRenew = { authority.deviceLocked() } }
        do { _ = try await probe(session); XCTFail("must fail") } catch { XCTAssertFalse(error is SignInExpiry) }
        try await Task.sleep(for: .milliseconds(100)) // A refusal would reach the gate by now.
        XCTAssertNotNil(gate.store)
        XCTAssertEqual(GatewayStub.state.withLock { $0.opens }, 1)
    }

    func testBothClocksCountDuringADeviceLock() async throws {
        let changes: [(name: String, change: (PhoneTestClock) -> Void, issue: SignInExpiry?)] = [
            ("a small step back", { $0.advance(120); $0.setWall(by: -119) }, nil),
            ("set back", { $0.advance(120); $0.setWall(by: -121) }, .clockBack),
            ("set forward", { $0.setWall(by: SignInWindow.away) }, .away),
            ("five minutes in spite of a step back", { $0.advance(SignInWindow.away); $0.setWall(by: -60) }, .away),
        ]
        for (name, change, issue) in changes {
            authCount = 0
            GatewayStub.reset(time.clock)
            let gate = try await connectedGate()
            gate.deviceLocked()
            change(time)
            gate.becameActive()
            XCTAssertEqual(gate.issue, issue?.message, name)
            if issue == nil { XCTAssertNotNil(gate.store, name) } else { assertDropped(gate) }
        }
    }

    func testADeviceLockNeverMovesTheTwelveHours() async throws {
        let gate = try await connectedGate()
        time.advance(SignInWindow.cap - 100)
        gate.deviceLocked()
        time.advance(50)
        gate.becameActive()
        XCTAssertNotNil(gate.store)
        gate.deviceLocked()
        time.advance(50)
        gate.becameActive()
        assertDropped(gate)
        XCTAssertEqual(gate.issue, SignInExpiry.cap.message)
    }

    /// The gateway never answers, so the sign-in or the pairing still runs at the lock.
    func testALockDuringASignInOrAPairingDropsEverything() async throws {
        for token in [nil, "held"] as [String?] {
            pair.pendingToken = token
            let gate = startedGate(mute: true)
            let opening = Task { await gate.unlock() }
            for _ in 0..<400 where gate.authority == nil { try await Task.sleep(for: .milliseconds(5)) }
            XCTAssertNotNil(gate.authority)
            XCTAssertTrue(gate.opening)
            gate.deviceLocked()
            await opening.value
            assertDropped(gate)
            XCTAssertFalse(gate.opening)
        }
    }

    func testARevokedDeviceLosesTheSessionAtItsFirstRequestAfterADeviceLock() async throws {
        let gate = try await connectedGate()
        let session = try XCTUnwrap(gate.session)
        gate.deviceLocked()
        GatewayStub.state.withLock { $0.rows = [:]; $0.challengeCode = 403 }
        gate.becameActive()
        let status = try await probe(session)
        XCTAssertEqual(status, 401)
        try await waitForLock(gate)
        assertDropped(gate)
        XCTAssertEqual(gate.issue, SignInExpiry.refused.message)
    }

    func testLockAndForgetMacDropEverythingAfterADeviceLock() async throws {
        let steps: [@MainActor (PhoneGate) -> Void] = [{ $0.lock() }, { $0.forget() }]
        for step in steps {
            authCount = 0
            GatewayStub.reset(time.clock)
            let gate = try await connectedGate()
            let session = try XCTUnwrap(gate.session)
            gate.deviceLocked()
            step(gate)
            assertDropped(gate)
            gate.becameActive()
            assertDropped(gate)
            XCTAssertThrowsError(try session.signed(URLRequest(url: session.base.appending(path: "probe")))) {
                XCTAssertEqual($0 as? SignInExpiry, .locked)
            }
        }
    }

    // MARK: The notices

    private func post(_ name: Notification.Name) { NotificationCenter.default.post(name: name, object: nil) }

    private func wait(_ what: String, until done: () -> Bool) async throws {
        for _ in 0..<200 where !done() { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertTrue(done(), what)
    }

    private func mount(_ view: some View) async throws {
        window?.isHidden = true
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let made = UIWindow(windowScene: scene)
        made.rootViewController = UIHostingController(rootView: view)
        made.makeKeyAndVisible()
        window = made
        try await Task.sleep(for: .milliseconds(500))
    }

    /// The session ends at the lock notice or at the return; the cover stands at that moment in both cases.
    func testCoverStandsBeforeTheLockIsHandledAndGoesAfterTheCheck() async throws {
        defer { post(Self.returnNotice) } // Also for the test app's own guard.
        for name in [Self.lockNotice, Self.returnNotice] {
            authCount = 0
            GatewayStub.reset(time.clock)
            let gate = try await connectedGate()
            let store = try XCTUnwrap(gate.store)
            let cover = PrivacyCover(), background = BackgroundTime()
            try await mount(Color.clear.modifier(SessionGuard(gate: gate, cover: cover, time: background)))
            post(UIApplication.didEnterBackgroundNotification)
            try await wait("the background task runs") { background.running }
            cover.hide() // Only the lock notice can show it again.
            if name == Self.returnNotice {
                post(Self.lockNotice)
                try await wait("the background task ends") { !background.running }
                XCTAssertNotNil(cover.window)
                XCTAssertTrue(gate.store === store)
            }
            time.advance(SignInWindow.away)
            var covered: Bool?
            store.atClose = { covered = cover.window != nil }
            post(name)
            try await wait("the session ends") { covered != nil }
            XCTAssertEqual(covered, true, name.rawValue)
            assertDropped(gate)
            if name == Self.lockNotice {
                XCTAssertNotNil(cover.window)
                post(Self.returnNotice)
            }
            try await wait("the cover goes") { cover.window == nil }
        }
    }

    /// The lock notice comes first here; the cover test has the other order. After the return a move to the background
    /// gets its task again.
    func testALockedDeviceStartsNoBackgroundTask() async throws {
        defer { post(Self.returnNotice) }
        let gate = try await connectedGate()
        let cover = PrivacyCover(), background = BackgroundTime()
        try await mount(Color.clear.modifier(SessionGuard(gate: gate, cover: cover, time: background)))
        post(Self.lockNotice)
        try await wait("the lock is handled") { cover.window != nil }
        post(UIApplication.didEnterBackgroundNotification)
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertFalse(background.running)
        XCTAssertNotNil(gate.store)
        post(Self.returnNotice)
        try await wait("the return is handled") { cover.window == nil }
        post(UIApplication.didEnterBackgroundNotification)
        try await wait("the background task runs") { background.running }
    }

    func testMicrophoneAndSpeechDoNotRestartAfterADeviceLock() async throws {
        defer { post(Self.returnNotice) }
        let store = SettingsMac.store(), key = ThreadKey(assistant: "sample", thread: "one")
        let chat = PhoneVoiceChat()
        try await mount(Color.clear.modifier(VoiceEnds(voiceChat: chat)))
        for mode in [PhoneVoice.Mode.dictation, .awake] {
            chat.attach(store: store, key: key)
            chat.voice.simulateRecognition(["water the ferns"], mode: mode)
            XCTAssertEqual(chat.voice.mode, mode)
            post(Self.lockNotice)
            try await wait("listening ends") { chat.voice.mode == .off }
            post(Self.returnNotice)
            try await Task.sleep(for: .milliseconds(200))
            XCTAssertEqual(chat.voice.mode, .off)
            XCTAssertFalse(chat.microphoneOn)
            XCTAssertFalse(chat.speaking)
        }
        chat.disconnect()
    }

    func testADeviceLockDeletesTheOpenPreviewFile() async throws {
        defer { post(Self.returnNotice) }
        let folder = URL.temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: folder) }
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false)
        let file = folder.appending(path: "garden.txt")
        try Data("Ferns".utf8).write(to: file)
        try await mount(WorkspaceMedia(store: SettingsMac.store(), threads: [], allThreads: [], thread: .constant(nil), search: "",
                                       revision: 0, filters: { EmptyView() }, share: { _ in }, openCanvas: { _ in }, previewURL: file))
        XCTAssertTrue(exists(file))
        post(Self.lockNotice)
        try await wait("the file goes") { !exists(folder) }
    }
}
