import AVFAudio
import UIKit
import XCTest
import LocalAuthentication
import os
@testable import Trusty

private final class UnreachableMac: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        client?.urlProtocol(self, didFailWithError: URLError(.notConnectedToInternet))
    }
    override func stopLoading() {}
}

private final class ReachableMac: URLProtocol, @unchecked Sendable {
    static let directoryRequests = OSAllocatedUnfairLock(initialState: 0)
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let url = request.url!
        let token = String(repeating: "a", count: 64)
        if url.lastPathComponent == "assistants" {
            Self.directoryRequests.withLock { $0 += 1 }
        }
        let payload = url.lastPathComponent == "assistants" ? ["default": "assistant"] : url.lastPathComponent == "challenge" ? ["challenge": token] : ["session": token, "identity": "offline-test"]
        let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: try! JSONEncoder().encode(payload))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

/// Accepts a request and never answers it.
private final class SilentMac: URLProtocol, @unchecked Sendable {
    static let started = OSAllocatedUnfairLock<AsyncStream<Void>.Continuation?>(initialState: nil)
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() { Self.started.withLock { _ = $0?.yield() } }
    override func stopLoading() {}
}

@MainActor final class OfflineUnlockTests: XCTestCase {
    /// #14210: without the refusal, the later requests raise an exception that ends the test process.
    func testALockEndsARunningRequestAndRefusesLaterOnes() async throws {
        let (started, signal) = AsyncStream<Void>.makeStream()
        SilentMac.started.withLock { $0 = signal }
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [SilentMac.self]
        let transport = SessionTransport(configuration: config)
        let request = URLRequest(url: URL(string: "https://offline.invalid/api")!)
        let running = Task { _ = try await transport.data(for: request) }
        for await _ in started { break }
        transport.invalidateAndCancel()
        do { try await running.value; XCTFail("the running request must end") } catch {}
        // The last running request has returned, so the session is invalidated now.
        do { _ = try await transport.data(for: request); XCTFail("refused") }
        catch { XCTAssertEqual((error as? URLError)?.code, .cancelled) }
        do { _ = try await transport.bytes(for: request); XCTFail("refused") }
        catch { XCTAssertEqual((error as? URLError)?.code, .cancelled) }
    }

    func testOfflineUnlockAndReconnectUseOneLocalAuthentication() async throws {
        let invite = try PairingInvitation(URL(string: "trustypair://pair?origin=https://offline.invalid&token=abcdefghijklmnopqrstuv")!)
        var pair = try PairedMac(invitation: invite, context: LAContext())
        pair.pendingToken = nil
        pair.identity = "offline-test"
        var authCount = 0
        var online = false
        let gate = PhoneGate(loadPair: { pair }, authorize: { _ in authCount += 1 }, handshakeConfiguration: {
            let config = URLSessionConfiguration.ephemeral
            config.protocolClasses = online ? [ReachableMac.self] : [UnreachableMac.self]
            return config
        })
        let saved = ConversationCache(identity: pair.origin.absoluteString + "/offline-test")
        let thread = ThreadKey(assistant: "offline-test", thread: "test-chat")
        let message = Message(id: "1", fromUser: false, text: "Saved on this iPad")
        SignInRecord().signedIn() // #13125: saved after a sign-in less than twelve hours ago.
        await saved.save([message], thread: thread, version: 1)
        await gate.unlock()
        let cache = try XCTUnwrap(gate.localCache)
        let rows = await cache.read([Message].self, thread: thread)
        XCTAssertEqual(rows?.first?.text, message.text)
        XCTAssertNil(gate.store)
        XCTAssertNotNil(gate.issue)
        await gate.unlock() // active again after a biometric sheet
        await gate.connect() // retry while the Mac is still unreachable
        XCTAssertTrue(cache === gate.localCache)
        XCTAssertEqual(authCount, 1)
        let initialCount = ReachableMac.directoryRequests.withLock { $0 }
        online = true
        await gate.connect()
        for _ in 0..<100 where ReachableMac.directoryRequests.withLock({ $0 }) == initialCount {
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTAssertEqual(ReachableMac.directoryRequests.withLock { $0 }, initialCount + 1)
        XCTAssertTrue(gate.store?.cache === cache)
        XCTAssertEqual(authCount, 1)
        gate.store?.drafts[thread] = "Dictated, not sent"
        gate.lock()
        await gate.unlock()
        XCTAssertNil(gate.localCache)
        XCTAssertNil(gate.store)
        XCTAssertEqual(authCount, 1)
        gate.enteredBackground()
        await gate.unlock()
        XCTAssertEqual(authCount, 2)
        XCTAssertEqual(gate.store?.drafts[thread], "Dictated, not sent", "#13703: an app switch keeps unsent words")
    }

    /// #13703: the lock ends the session while Send waits for the last dictated words.
    func testALockDuringTheSendWaitKeepsTheWordsAndStartsNoRequest() async throws {
        let invite = try PairingInvitation(URL(string: "trustypair://pair?origin=https://offline.invalid&token=abcdefghijklmnopqrstuv")!)
        var pair = try PairedMac(invitation: invite, context: LAContext())
        pair.pendingToken = nil
        pair.identity = "offline-test"
        let gate = PhoneGate(loadPair: { pair }, authorize: { _ in }, handshakeConfiguration: {
            let config = URLSessionConfiguration.ephemeral
            config.protocolClasses = [ReachableMac.self]
            return config
        })
        await gate.unlock()
        let store = try XCTUnwrap(gate.store)
        let key = ThreadKey(assistant: "sample", thread: "thread")
        store.selection = key
        store.messages[key] = []
        store.drafts[key] = "Book"
        let chat = PhoneVoiceChat()
        chat.attach(store: store, key: key)
        chat.voice.simulateRecognition(["a table"], mode: .dictation)
        let sending = Task { await chat.send(store: store, key: key) }
        for _ in 0..<100 where !chat.voice.awaitsLastResult { try await Task.sleep(for: .milliseconds(2)) }
        XCTAssertTrue(chat.voice.awaitsLastResult)
        gate.lock()
        await sending.value // At most half a second.
        XCTAssertEqual(store.messages[key]?.count, 0)
        XCTAssertNil(store.errors[key], "no request starts on the closed session")
        chat.disconnect()
        gate.enteredBackground()
        await gate.unlock()
        XCTAssertFalse(try XCTUnwrap(gate.store) === store)
        XCTAssertEqual(gate.store?.drafts[key], "Book a table")
        gate.lock()
    }

    /// #13703: held words need an unlock, and another pairing or a forgotten Mac never gets them.
    func testHeldDraftsStayWithTheirPairingAndGoWhenItIsForgotten() async throws {
        func pairing() throws -> PairedMac {
            let link = URL(string: "trustypair://pair?origin=https://offline.invalid&token=abcdefghijklmnopqrstuv")!
            var pair = try PairedMac(invitation: PairingInvitation(link), context: LAContext())
            pair.pendingToken = nil
            pair.identity = "offline-test"
            return pair
        }
        var pair = try pairing()
        let gate = PhoneGate(loadPair: { pair }, authorize: { _ in }, handshakeConfiguration: {
            let config = URLSessionConfiguration.ephemeral
            config.protocolClasses = [ReachableMac.self]
            return config
        })
        let key = ThreadKey(assistant: "offline-test", thread: "held")
        await gate.unlock()
        gate.store?.drafts[key] = "Held"
        gate.lock() // #13125: a short trip to the background or a device lock is no lock of the app any more.
        gate.enteredBackground()
        XCTAssertNil(gate.store, "nothing to show or read while locked")
        XCTAssertNil(gate.localCache)
        await gate.unlock()
        XCTAssertEqual(gate.store?.drafts[key], "Held")
        gate.lock()
        gate.enteredBackground()
        pair = try pairing()
        await gate.unlock()
        XCTAssertNotNil(gate.store)
        XCTAssertNil(gate.store?.drafts[key], "another pairing")
        gate.store?.drafts[key] = "Held"
        gate.forget()
        gate.enteredBackground()
        await gate.unlock()
        XCTAssertNotNil(gate.store)
        XCTAssertNil(gate.store?.drafts[key], "a forgotten Mac")
    }

    /// #14459: "Forget Mac", another pairing and a new one leave no saved message behind.
    func testForgettingTheMacOrPairingAnewRemovesTheSavedMessage() async throws {
        let place = ConversationCache.unsentFile()
        defer { try? FileManager.default.removeItem(at: place) }
        func pairing() throws -> PairedMac {
            let link = URL(string: "trustypair://pair?origin=https://offline.invalid&token=abcdefghijklmnopqrstuv")!
            var pair = try PairedMac(invitation: PairingInvitation(link), context: LAContext())
            pair.pendingToken = nil
            pair.identity = "offline-test"
            return pair
        }
        var pair: PairedMac? = try pairing()
        func start() -> PhoneGate {
            PhoneGate(loadPair: { pair }, authorize: { _ in }, handshakeConfiguration: {
                let config = URLSessionConfiguration.ephemeral
                config.protocolClasses = [ReachableMac.self]
                return config
            })
        }
        var gate = start()
        let cache = ConversationCache(identity: "https://offline.invalid/offline-test")
        func leave() async throws {
            try await cache.keepUnsent(.init(key: ThreadKey(assistant: "offline-test", thread: "held"), text: "Held"))
            XCTAssertTrue(FileManager.default.fileExists(atPath: place.path))
        }
        try await leave()
        await gate.unlock()
        XCTAssertNotNil(gate.store)
        XCTAssertTrue(FileManager.default.fileExists(atPath: place.path), "the same pairing after a new start")
        gate.lock()
        gate.enteredBackground()
        pair = try pairing()
        await gate.unlock()
        XCTAssertFalse(FileManager.default.fileExists(atPath: place.path), "another pairing")
        try await leave()
        try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: place.path) // Also one that cannot be read.
        gate.forget()
        XCTAssertFalse(FileManager.default.fileExists(atPath: place.path), "a forgotten Mac")
        try await leave()
        pair = nil
        gate = start()
        await gate.connect(invite: try PairingInvitation(URL(string: "trustypair://pair?origin=https://other.invalid&token=abcdefghijklmnopqrstuv")!))
        XCTAssertFalse(FileManager.default.fileExists(atPath: place.path), "a new pairing")
        gate.forget() // Also removes the pairing that `connect` saved.
    }

    func testCancelledAuthenticationStaysLocked() async throws {
        let invite = try PairingInvitation(URL(string: "trustypair://pair?origin=https://offline.invalid&token=abcdefghijklmnopqrstuv")!)
        let pair = try PairedMac(invitation: invite, context: LAContext())
        var attempts = 0
        let gate = PhoneGate(loadPair: { pair }, authorize: { _ in
            attempts += 1
            throw CancellationError()
        })
        await gate.unlock()
        await gate.unlock()
        XCTAssertEqual(attempts, 1)
        XCTAssertNil(gate.localCache)
        XCTAssertNil(gate.store)
    }
}

final class WakePhraseTests: XCTestCase {
    func testAddressAfterAmbientSpeechAndRevisedHypothesis() {
        var turn = PhoneVoiceTurn()
        XCTAssertFalse(turn.observe("a little chatter", waiting: true, final: false))
        XCTAssertTrue(turn.observe("a little chatter hey trustee check", waiting: true, final: false))
        _ = turn.observe("a little chatter Hey, Trusty! Check trains", waiting: false, final: true)
        XCTAssertEqual(turn.words, "Check trains")
    }

    func testAddressAcrossRecognitionRequests() {
        var turn = PhoneVoiceTurn()
        XCTAssertFalse(turn.observe("Okay hey", waiting: true, final: true))
        XCTAssertTrue(turn.observe("Trustee", waiting: true, final: false))
        _ = turn.observe("Trustee find trains", waiting: false, final: true)
        XCTAssertEqual(turn.words, "find trains")
    }

    func testWakePhraseWithSeparatedSounds() {
        var turn = PhoneVoiceTurn()
        XCTAssertTrue(turn.observe("Hay Trust E, check trains", waiting: true, final: true))
        XCTAssertEqual(turn.words, "check trains")
    }

    func testWakePhraseAcrossReplacingPartials() {
        var turn = PhoneVoiceTurn()
        XCTAssertFalse(turn.observe("Hey", waiting: true, final: false))
        XCTAssertTrue(turn.observe("Trustee check trains", waiting: true, final: false))
        XCTAssertEqual(turn.words, "check trains")
    }

    func testSimilarWordsStayInStandby() {
        var turn = PhoneVoiceTurn()
        XCTAssertFalse(turn.observe("they trust you", waiting: true, final: true))
        XCTAssertTrue(turn.words.isEmpty)
    }
}

@MainActor final class PlaybackOnsetTests: XCTestCase {
    func testQuietLeadInAndIsolatedSpikeDoNotRevealTheReply() {
        XCTAssertFalse(PhoneSpeechOutput.hasSignal(Data(repeating: 0, count: 4096)))
        var samples = [Int16](repeating: 0, count: 64)
        samples[0] = .max
        XCTAssertFalse(samples.withUnsafeBytes { PhoneSpeechOutput.hasSignal(Data($0)) })
        for i in 10..<30 { samples[i] = i.isMultiple(of: 2) ? 900 : -900 }
        XCTAssertTrue(samples.withUnsafeBytes { PhoneSpeechOutput.hasSignal(Data($0)) })
        XCTAssertEqual(samples.withUnsafeBytes { PhoneSpeechOutput.signalPrefixBytes(Data($0)) }, 42)
    }
}

final class InterruptionClipTests: XCTestCase {
    @MainActor func testOfflineAcknowledgmentsAreBundled() {
        for name in ["voice-listening", "voice-go-ahead"] {
            let data = NSDataAsset(name: name)?.data
            XCTAssertGreaterThan(data?.count ?? 0, 12000)
            XCTAssertEqual(data?.count.isMultiple(of: 2), true)
        }
    }
}

final class BedrockEnvelopeTests: XCTestCase {
    private let operation = "/model/us.anthropic.claude-sonnet-4-6/converse"
    private func envelope(_ url: String) -> DeviceBedrockRequest {
        DeviceBedrockRequest(url: URL(string: url)!, headers: ["Authorization": "AWS4-HMAC-SHA256 fixture"], body: Data([123, 125]))
    }
    func testSignedBodyIsUnchanged() throws {
        let valid = envelope("https://bedrock-runtime.us-east-1.amazonaws.com" + operation)
        let request = try valid.request()
        XCTAssertEqual(request.httpBody, valid.body)
        XCTAssertEqual(request.httpMethod, "POST")
    }
    func testRejectsRedirectTargetsAndWrongModel() {
        for url in ["https://example.org" + operation, "https://bedrock-runtime.us-west-2.amazonaws.com/model/other/converse",
                    "http://bedrock-runtime.us-east-1.amazonaws.com" + operation] {
            XCTAssertThrowsError(try envelope(url).request())
        }
    }
}

@MainActor final class VoiceEntryModeTests: XCTestCase {
    func testFirstTapWakesAndStandbyIsExplicit() {
        let voice = PhoneVoice()
        voice.toggleDialogue()
        XCTAssertEqual(voice.mode, .awake)
        voice.standby()
        XCTAssertEqual(voice.mode, .standby)
        voice.stop()
    }
}

final class InterruptionGateTests: XCTestCase {
    func testPlaybackAndResidualEchoNeverEnterRecognition() {
        var gate = PhoneInterruptionGate()
        gate.monitor(true)
        for _ in 0..<30 { XCTAssertFalse(gate.retainForRecognition(rms: 0.08, seconds: 0.02)) }
        gate.didPause(tail: 0.32)
        for _ in 0..<15 { XCTAssertFalse(gate.retainForRecognition(rms: 0.06, seconds: 0.02)) }
        for _ in 0..<30 { _ = gate.retainForRecognition(rms: 0.001, seconds: 0.02) }
        XCTAssertFalse(gate.confirmed)
    }

    func testContinuedSpeechAfterDrainConfirmsInterruption() {
        var gate = PhoneInterruptionGate()
        gate.monitor(true)
        gate.didPause(tail: 0.32)
        for _ in 0..<17 { _ = gate.retainForRecognition(rms: 0.04, seconds: 0.02) }
        XCTAssertFalse(gate.confirmed)
        for _ in 0..<7 { XCTAssertTrue(gate.retainForRecognition(rms: 0.04, seconds: 0.02)) }
        XCTAssertTrue(gate.confirmed)
        gate.monitor(true)
        XCTAssertFalse(gate.confirmed)
        XCTAssertFalse(gate.retainForRecognition(rms: 0.04, seconds: 0.02))
    }
}

#if TRUSTY_ACOUSTIC_TEST && !targetEnvironment(simulator)
/// Run explicitly on an unlocked, quiet iPhone with the built-in speaker.
@MainActor final class SpeakerAcousticTests: XCTestCase {
    func testMicrophoneStartsOnFirstTapAfterRepeatedStops() async throws {
        let capture = PhoneVoice()
        defer { capture.stop() }
        for _ in 0..<3 {
            capture.toggleDialogue()
            for _ in 0..<100 where !capture.listening && capture.issue == nil {
                try await Task.sleep(for: .milliseconds(100))
            }
            XCTAssertTrue(capture.listening, capture.issue ?? "First tap did not start capture")
            guard capture.listening else { return }
            XCTAssertTrue(capture.engine.isRunning)
            capture.stop()
        }
    }

    func testMarinCannotSubmitOrInterruptHerOwnReply() async throws {
        try await runSpeakerTrial(externalSpeech: false)
    }

    #if TRUSTY_EXTERNAL_SPEAKER_TEST
    func testIndependentVoiceReachesPhone() async throws {
        let capture = PhoneVoice()
        defer { capture.stop() }
        var words = ""
        capture.onUtterance = { words = $0 }
        capture.toggleDialogue()
        for _ in 0..<100 where !capture.listening && capture.issue == nil {
            try await Task.sleep(for: .milliseconds(100))
        }
        XCTAssertTrue(capture.listening, capture.issue ?? "Capture did not start")
        try Data(String(Int(Date().timeIntervalSince1970)).utf8).write(to: URL.cachesDirectory.appending(path: "external-speaker-ready"), options: .atomic)
        for _ in 0..<150 where words.isEmpty { try await Task.sleep(for: .milliseconds(100)) }
        XCTAssertTrue(words.localizedCaseInsensitiveContains("weather"), "Independent speech did not reach recognition")
    }

    func testIndependentVoiceCanInterruptMarin() async throws {
        try await runSpeakerTrial(externalSpeech: true)
    }
    #endif

    private func runSpeakerTrial(externalSpeech: Bool) async throws {
        let originalIdleSetting = UIApplication.shared.isIdleTimerDisabled
        UIApplication.shared.isIdleTimerDisabled = true
        defer { UIApplication.shared.isIdleTimerDisabled = originalIdleSetting }
        let capture = PhoneVoice()
        defer { capture.onPlaybackStop = nil; capture.stop() }
        capture.toggleDialogue()
        for _ in 0..<100 where !capture.listening && capture.issue == nil {
            try await Task.sleep(for: .milliseconds(100))
        }
        XCTAssertTrue(capture.listening, capture.issue ?? "Capture did not start")
        guard capture.listening else { return }
        let session = AVAudioSession.sharedInstance()
        XCTAssertTrue(session.currentRoute.outputs.contains { $0.portType == .builtInSpeaker })
        XCTAssertGreaterThan(session.outputVolume, 0)
        let clip = try XCTUnwrap(NSDataAsset(name: "voice-go-ahead")?.data)
        let samples = [UInt8](clip)
        let format = try XCTUnwrap(AVAudioFormat(standardFormatWithSampleRate: 24000, channels: 1))
        let frames = samples.count / 2
        let repeats = externalSpeech ? 24 : 5
        let buffer = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: UInt32(frames * repeats)))
        buffer.frameLength = buffer.frameCapacity
        let output = try XCTUnwrap(buffer.floatChannelData?[0])
        for index in 0..<Int(buffer.frameLength) {
            let offset = (index % frames) * 2
            output[index] = Float(Int16(bitPattern: UInt16(samples[offset]) | UInt16(samples[offset + 1]) << 8)) / 32768
        }
        var pauses = 0
        var resumes = 0
        var interruptions = 0
        var submissions = [String]()
        capture.onUtterance = { submissions.append($0) }
        capture.onPlaybackStop = { interruptions += 1; capture.player.stop() }
        capture.onPlaybackPause = { pause in
            if pause { pauses += 1; capture.player.pause() } else { resumes += 1; capture.player.play() }
        }
        capture.setPlayback(active: true, text: "Go ahead")
        let (drained, writer) = AsyncStream<Void>.makeStream()
        capture.player.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { @Sendable _ in writer.finish() }
        capture.player.play()
        if externalSpeech {
            try Data(String(Int(Date().timeIntervalSince1970)).utf8).write(to: URL.cachesDirectory.appending(path: "external-speaker-ready"), options: .atomic)
        }
        let timeout = Task {
            try await Task.sleep(for: .seconds(20))
            XCTFail("Playback did not drain; playing=\(capture.player.isPlaying), capture=\(String(describing: capture.issue)), interruptions=\(interruptions), pauses=\(pauses)/\(resumes), node=\(String(describing: capture.player.lastRenderTime)), state=\(capture.mode), engine=\(capture.engine.isRunning)")
            writer.finish()
        }
        for await _ in drained {}
        timeout.cancel()
        capture.setPlayback(active: false)
        if externalSpeech {
            for _ in 0..<100 where submissions.isEmpty {
                try await Task.sleep(for: .milliseconds(100))
            }
            XCTAssertEqual(interruptions, 1, "Pauses: \(pauses), resumes: \(resumes), capture: \(String(describing: capture.issue))")
            XCTAssertEqual(submissions.count, 1)
            XCTAssertTrue(submissions.first?.localizedCaseInsensitiveContains("weather") == true)
        } else {
            try await Task.sleep(for: .seconds(3))
            XCTAssertTrue(capture.listening)
            XCTAssertEqual(interruptions, 0)
            XCTAssertTrue(submissions.isEmpty)
        }
    }
}
#endif
