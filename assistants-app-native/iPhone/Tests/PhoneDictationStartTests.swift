import AVFAudio
import Speech
import XCTest
@testable import Trusty

/// Why: #14218, #13447: the first words were lost, because the app looked ready before it recorded.
/// What: drives `PhoneVoice` and `PhoneVoiceInput` with numbered buffers from a made-up microphone.
/// Test: this file.
@MainActor final class PhoneDictationStartTests: XCTestCase {
    private var requests: [NotedRequest] = []
    private var microphone = MadeUpMicrophone()

    override func setUp() async throws {
        requests = []
        microphone = MadeUpMicrophone()
    }

    private func makeVoice() -> PhoneVoice {
        PhoneVoice(microphone: microphone) { [weak self] in
            let request = NotedRequest()
            self?.requests.append(request)
            return request
        }
    }

    private func wait(_ what: String, _ ready: () -> Bool) async throws {
        for _ in 0..<800 where !ready() { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertTrue(ready(), what)
    }

    /// Starts `voice` and lets buffer 1 arrive.
    private func start(_ voice: PhoneVoice, dialogue: Bool = false) async throws {
        let opened = microphone.opened
        if dialogue { voice.toggleDialogue() } else { voice.dictate() }
        try await wait("open") { self.microphone.opened > opened }
        microphone.hear(1)
        try await wait("listening") { voice.listening }
    }

    // MARK: Every buffer reaches a request

    func testBuffersBeforeTheRequestGoToItFirst() {
        let input = PhoneVoiceInput(), request = NotedRequest()
        for number in 1...3 { input.receive(sound(number)) }
        input.activate(request)
        input.receive(sound(4))
        XCTAssertEqual(request.heard, [1, 2, 3, 4])
    }

    func testBuffersBetweenTwoRequestsGoToTheSecond() {
        let input = PhoneVoiceInput(), first = NotedRequest(), second = NotedRequest(), id = UUID()
        input.activate(first, id: id)
        input.receive(sound(1))
        input.reported(id, text: true, ended: true)
        input.receive(sound(2))
        input.receive(sound(3))
        input.activate(second)
        input.reported(id, text: false, ended: true) // A late report of the first ends nothing.
        input.receive(sound(4))
        XCTAssertEqual(first.heard, [1])
        XCTAssertTrue(first.ended)
        XCTAssertEqual(second.heard, [2, 3, 4])
        XCTAssertFalse(second.ended)
    }

    func testARequestThatEndsWithoutTextGivesItsLastSecondToTheNext() {
        let input = PhoneVoiceInput(), second = NotedRequest(), id = UUID()
        input.activate(NotedRequest(), id: id)
        for number in 1...15 { input.receive(sound(number)) } // 0.1 s each.
        input.reported(id, text: false, ended: true)
        input.receive(sound(16))
        input.activate(second)
        XCTAssertEqual(second.heard, Array(6...16))
    }

    func testNothingIsKeptAfterListeningEnds() {
        let input = PhoneVoiceInput(), request = NotedRequest()
        input.activate(NotedRequest())
        input.finish()
        input.receive(sound(1))
        input.activate(request)
        XCTAssertEqual(request.heard, [])
    }

    func testTheFirstAndTheSecondActivationKeepEveryBuffer() async throws {
        let voice = makeVoice()
        for activation in 1...2 {
            try await start(voice)
            for number in 2...5 { microphone.hear(number) }
            XCTAssertEqual(requests.last?.heard, [1, 2, 3, 4, 5], "activation \(activation)")
            voice.simulateLastResult(nil)
            microphone.hear(6)
            XCTAssertEqual(requests.last?.heard, [6], "the next request, activation \(activation)")
            voice.stop()
        }
        XCTAssertEqual(requests.count, 4)
    }

    func testTheMicrophoneIsOpenAsSoonAsAReplyEnds() async throws {
        let voice = makeVoice()
        try await start(voice, dialogue: true)
        voice.setPlayback(active: true, text: "Go ahead.")
        XCTAssertTrue(microphone.muted)
        XCTAssertFalse(voice.listening)
        microphone.hear(2)
        voice.setPlayback(active: false)
        XCTAssertFalse(microphone.muted)
        XCTAssertTrue(voice.listening)
        microphone.hear(3)
        XCTAssertEqual(requests.last?.heard, [3], "nothing from the time of the reply")
        voice.stop()
    }

    func testOnlyTheEndOfTheReplyInTheRoomIsTakenOut() {
        let end = ContinuousClock.now
        let inTail = end + .milliseconds(200), later = end + .milliseconds(900)
        var echo = PhoneEcho(reference: "The table is booked for tomorrow.", ended: end)
        XCTAssertEqual(echo.removed(from: "Tomorrow", voiced: inTail), "")
        XCTAssertEqual(echo.removed(from: "tomorrow. call the garage", voiced: later), "call the garage")
        var user = PhoneEcho(reference: "The table is booked for tomorrow.", ended: end)
        XCTAssertEqual(user.removed(from: "tomorrow", voiced: later), "tomorrow", "the user says it")
        XCTAssertEqual(user.removed(from: "yes", voiced: inTail), "yes", "not in the reply")
    }

    // MARK: The sign

    func testTheSignComesWithTheFirstSound() async throws {
        let voice = makeVoice()
        microphone.holdsOpen = true
        voice.prepare()
        XCTAssertEqual(microphone.asked, 0, "nothing before the tap")
        XCTAssertEqual(voice.sign, .off)
        voice.dictate()
        XCTAssertEqual(voice.sign, .starting)
        try await wait("open") { self.microphone.opening }
        XCTAssertEqual(voice.sign, .starting)
        microphone.release()
        try await wait("opened") { self.microphone.opened == 1 }
        XCTAssertEqual(requests.count, 1, "the request is there before the first buffer")
        try await Task.sleep(for: .milliseconds(80))
        XCTAssertEqual(voice.sign, .starting, "no buffer yet")
        microphone.hear(0)
        try await Task.sleep(for: .milliseconds(80))
        XCTAssertEqual(voice.sign, .starting, "digital silence")
        microphone.hear(1)
        try await wait("listening") { voice.sign == .listening }
        XCTAssertEqual(requests.first?.heard, [0, 1])
        voice.finishDictation()
        XCTAssertEqual(voice.sign, .finishing)
        voice.stop()
        XCTAssertEqual(voice.sign, .off)
    }

    func testAStartThatFailsSaysSo() async throws {
        let cases: [(String, (MadeUpMicrophone) -> Void)] = [
            ("Allow microphone", { $0.refusal = "Allow microphone access in Settings to use voice." }),
            ("No route", { $0.failure = "No route" }),
            ("Voice needs your permission", { $0.holdsPermission = true }),
            ("The microphone didn’t start", { $0.holdsOpen = true })
        ]
        for (message, set) in cases {
            microphone = MadeUpMicrophone()
            set(microphone)
            let voice = makeVoice()
            voice.startLimits = (.milliseconds(100), .milliseconds(100))
            voice.dictate()
            try await wait(message) { voice.issue != nil }
            XCTAssertEqual(voice.issue?.hasPrefix(message), true, voice.issue ?? "")
            XCTAssertEqual(voice.sign, .off)
            microphone.release() // A late answer changes nothing.
            try await Task.sleep(for: .milliseconds(30))
            XCTAssertEqual(voice.sign, .off, message)
        }
    }

    func testAStartWithoutSoundAndAMicrophoneThatStopsSaySo() async throws {
        let silent = makeVoice()
        silent.dictate()
        try await wait("no sound") { silent.issue != nil }
        XCTAssertEqual(silent.issue?.hasPrefix("No sound arrives"), true)
        let voice = makeVoice()
        try await start(voice)
        microphone.isRunning = false
        try await wait("stopped") { voice.issue != nil }
        XCTAssertEqual(voice.issue?.hasPrefix("The microphone stopped"), true)
        XCTAssertEqual(voice.sign, .off)
    }

    func testATapDuringTheStartCancelsIt() async throws {
        let voice = makeVoice()
        microphone.holdsOpen = true
        voice.dictate()
        try await wait("open") { self.microphone.opening }
        voice.dictate()
        XCTAssertEqual(voice.sign, .off)
        microphone.release()
        try await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(voice.sign, .off)
        XCTAssertNil(voice.issue)
    }

    // MARK: Last words

    func testALastResultAfterASecondIsKeptAndTheWaitEnds() {
        for late in [true, false] {
            let voice = PhoneVoice()
            var kept: [String] = []
            voice.onKeep = { kept.append($0) }
            voice.simulateRecognition(["call the"], mode: .dictation)
            voice.finishDictation()
            voice.simulateSilence(seconds: 1)
            XCTAssertTrue(voice.awaitsLastResult)
            voice.finishDictation() // A second tap does not cut it.
            if late { voice.simulateLastResult("call the garage") } else { voice.simulateSilence(seconds: 0.3) }
            XCTAssertEqual(kept, [late ? "call the garage" : "call the"])
            XCTAssertEqual(voice.mode, .off)
        }
    }

    func testAConversationTurnDoesNotWaitLonger() {
        let voice = PhoneVoice()
        var sent: [String] = []
        voice.onUtterance = { sent.append($0) }
        voice.simulateRecognition(["call the garage"], mode: .awake)
        voice.simulateSilence(seconds: 1.4)
        voice.simulateSilence(seconds: 0.4)
        XCTAssertEqual(sent, ["call the garage"])
        voice.stop()
    }

    func testSoundStillOnItsWayAtTheLastTapIsHeard() async throws {
        let voice = makeVoice()
        try await start(voice)
        voice.finishDictation()
        microphone.hear(2)
        XCTAssertEqual(requests.first?.heard, [1, 2])
        try await wait("closed") { self.requests.first?.ended == true }
        voice.stop()
    }
}

/// 0.1 s of sound with the value `number` / 100; zero is digital silence.
private func sound(_ number: Int) -> AVAudioPCMBuffer {
    let format = AVAudioFormat(standardFormatWithSampleRate: 16_000, channels: 1)!
    let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 1600)!
    buffer.frameLength = 1600
    for index in 0..<1600 { buffer.floatChannelData![0][index] = Float(number) / 100 }
    return buffer
}

/// Notes the numbers of the buffers it gets.
private final class NotedRequest: SFSpeechAudioBufferRecognitionRequest {
    private(set) var heard: [Int] = []
    private(set) var ended = false
    override func append(_ buffer: AVAudioPCMBuffer) {
        heard.append(Int((buffer.floatChannelData![0][0] * 100).rounded()))
    }
    override func endAudio() { ended = true }
}

@MainActor private final class MadeUpMicrophone: PhoneMicrophone {
    var isRunning = false
    var refusal: String?, failure: String?
    var holdsPermission = false, holdsOpen = false
    private(set) var asked = 0, opened = 0
    private(set) var opening = false, muted = false
    private var input: PhoneVoiceInput?
    private var held: CheckedContinuation<Void, Never>?

    func hear(_ number: Int) { input?.receive(sound(number)) }
    func release() { held?.resume(); held = nil }

    func prepare() {}
    func authorize() async throws {
        asked += 1
        if holdsPermission { await withCheckedContinuation { held = $0 } }
        if let refusal { throw ChatError(refusal) }
    }
    func recognizer(dictation: Bool) throws -> SFSpeechRecognizer? { nil }
    func open(_ id: UUID, input: PhoneVoiceInput, ready: () -> Void,
              events: @escaping @MainActor (PhoneMicrophoneEvent) -> Void) async throws {
        opening = true
        if holdsOpen { await withCheckedContinuation { held = $0 } }
        try Task.checkCancellation()
        if let failure { throw ChatError(failure) }
        self.input = input
        ready()
        isRunning = true
        opened += 1
    }
    func mute(_ muted: Bool) { self.muted = muted }
    func close(_ id: UUID) { isRunning = false }
}
