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

    // MARK: The turn after a reply

    /// One turn after a spoken reply. `sounds`: what the microphone hears, each after a wait in seconds.
    /// The words come after the sound with the number `wordsAfter`. Returns what was sent, kept and noted.
    private func turn(after reply: String, _ words: String, sounds: [(wait: Double, level: Float)],
                      wordsAfter: Int) async throws -> (sent: [String], kept: [String], note: String?) {
        let voice = makeVoice()
        var sent: [String] = [], kept: [String] = []
        voice.onUtterance = { sent.append($0) }
        voice.onKeep = { kept.append($0) }
        try await start(voice, dialogue: true)
        voice.setPlayback(active: true, text: reply)
        voice.setPlayback(active: false)
        for (index, sound) in sounds.enumerated() {
            if sound.wait > 0 { try await Task.sleep(for: .seconds(sound.wait)) }
            microphone.hear(level: sound.level)
            if index + 1 == wordsAfter { voice.simulateRecognition([words], mode: .awake) }
        }
        voice.simulateTurnEnd()
        let result = (sent, kept, voice.note)
        XCTAssertEqual(voice.listening, sent.isEmpty, "the conversation goes on")
        voice.stop()
        XCTAssertEqual(voice.note, result.2, "it stays with the words in the box")
        voice.clearNote()
        XCTAssertNil(voice.note)
        return result
    }

    func testATurnThatMayBeTheReplyWaitsForSend() async throws {
        let reply = "The table is booked for tomorrow."
        let cases: [(String, String, String, [(wait: Double, level: Float)], Int)] = [
            ("echo, then noise", reply, "tomorrow", [(0, 0.02), (0.6, 0.05)], 1),
            ("half a word, then noise", reply, "row", [(0, 0.004), (0.6, 0.05)], 2),
            ("words before anything loud", reply, "row", [(0.6, 0.004), (0.1, 0.05)], 1),
            ("a soft real answer", reply, "the second one", [(0.6, 0.005)], 1),
            ("a reply that ends in yes", "Shall I send it? Say yes.", "yes", [(0, 0.02), (0.6, 0.05)], 1),
            ("a quick real answer", reply, "tell me more", [(0.1, 0.05)], 1)
        ]
        for (name, reply, words, sounds, after) in cases {
            let result = try await turn(after: reply, words, sounds: sounds, wordsAfter: after)
            XCTAssertEqual(result.sent, [], name)
            XCTAssertEqual(result.kept, [words], name + ": every word is in the box")
            XCTAssertEqual(result.note, PhoneReplyEcho.note, name)
        }
    }

    func testANormalAnswerAfterOneSecondIsSent() async throws {
        for words in ["yes", "tomorrow", "call the garage"] {
            let result = try await turn(after: "Is it tomorrow?", words, sounds: [(1, 0.05)], wordsAfter: 1)
            XCTAssertEqual(result.sent, [words])
            XCTAssertEqual(result.kept, [])
            XCTAssertNil(result.note)
        }
    }

    /// The approval takes "yes" and "yes <id>"; the reply itself may have said it.
    func testAYesAfterAReplyThatSaysYesWaitsForSend() async throws {
        for (reply, words, waits) in [("Shall I send it? Say yes.", "Yes.", true), ("Say yes 7 to send it.", "yes 7", true),
                                      ("Say yes pa-1a2b to send it.", "yes pa-1a2b", true),
                                      ("Shall I send it?", "Yes.", false), ("I sent it yesterday.", "yes", false),
                                      ("Say yes to send it.", "yes but change the subject", false),
                                      ("Say yes to send it.", "yesterday", false)] {
            let result = try await turn(after: reply, words, sounds: [(1.2, 0.05)], wordsAfter: 1)
            XCTAssertEqual(result.kept, waits ? [words] : [], reply + " / " + words)
            XCTAssertEqual(result.sent, waits ? [] : [words], reply + " / " + words)
        }
    }

    /// In a car: faint noise from the first moment on, and the answer after more than a second.
    func testSteadyNoiseMarksOnlyAnAnswerThatIsSoft() async throws {
        let noise: [(wait: Double, level: Float)] = [(0, 0.004), (0.3, 0.004), (0.3, 0.004), (0.3, 0.004), (0.3, 0.004)]
        for (level, waits) in [(Float(0.05), false), (0.006, true)] {
            let result = try await turn(after: "Which one?", "the second one", sounds: noise + [(0.1, level)], wordsAfter: 6)
            XCTAssertEqual(result.kept, waits ? ["the second one"] : [], "level \(level)")
            XCTAssertEqual(result.sent, waits ? [] : ["the second one"], "level \(level)")
        }
        let before = requests.count
        let early = try await turn(after: "Which one?", "which", sounds: noise + [(0.1, 0.05)], wordsAfter: 2)
        XCTAssertEqual(early.kept, ["which"], "words in the first second")
        XCTAssertEqual(requests.count - before, 3, "start, reply end, next turn: running words are not cut")
    }

    func testTheStartOfAnAnswerOutlivesTheEndOfTheEcho() {
        let input = PhoneVoiceInput(), second = NotedRequest()
        input.activate(NotedRequest())
        for number in 1...5 { input.receive(sound(number)) }
        input.activate(second, last: 0.3)
        input.receive(sound(6))
        XCTAssertEqual(second.heard, [3, 4, 5, 6])
        XCTAssertEqual(input.reading.sounded, input.reading.loud)
    }

    /// A very quiet word 0.4 to 1 s after the reply: all sound after its 0.32 s tail goes to the next request.
    func testAQuietWordSoonAfterAReplyIsHeardAgain() async throws {
        let voice = makeVoice()
        try await start(voice, dialogue: true)
        voice.setPlayback(active: true, text: "Which one?")
        voice.setPlayback(active: false)
        let before = requests.count
        for _ in 1...10 { microphone.hear(level: 0.002) } // 0.1 s each.
        try await wait("the request after the reply's tail") { requests.count > before }
        XCTAssertEqual(requests.last?.heard.count, 6)
        voice.stop()
    }

    /// A request that ended by itself leaves its sound, perhaps the reply's tail, to the next one: so the mark stays.
    func testSoundBetweenTwoRequestsKeepsItsMark() {
        let input = PhoneVoiceInput(), second = NotedRequest(), id = UUID()
        input.activate(NotedRequest(), id: id)
        input.receive(sound(level: 0.005))
        input.reported(id, text: false, ended: true)
        input.activate(second, last: 0.6)
        XCTAssertEqual(second.heard.count, 1)
        XCTAssertNotNil(input.reading.sounded)
    }

    /// The kept "yes" stays in the box: the next turn sends its own words only.
    func testAKeptYesIsNotSentWithTheNextTurn() async throws {
        let voice = makeVoice()
        var sent: [String] = [], kept: [String] = []
        voice.onUtterance = { sent.append($0) }
        voice.onKeep = { kept.append($0) }
        try await start(voice, dialogue: true)
        voice.setPlayback(active: true, text: "Say yes.")
        voice.setPlayback(active: false)
        microphone.hear(2)
        voice.simulateRecognition(["yes"], mode: .awake)
        voice.simulateTurnEnd()
        microphone.hear(3)
        voice.simulateRecognition(["what is next"], mode: .awake)
        voice.simulateTurnEnd()
        XCTAssertEqual(kept, ["yes"])
        XCTAssertEqual(sent, ["what is next"])
        voice.stop()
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

    func testATapBetweenTwoRequestsKeepsTheLastSound() async throws {
        let voice = makeVoice()
        try await start(voice)
        voice.finishDictation()
        voice.simulateLastResult("call the")
        microphone.hear(2)
        XCTAssertEqual(voice.sign, .finishing)
        XCTAssertEqual(requests.last?.heard, [2])
        try await wait("closed") { self.requests.last?.ended == true }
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
private func sound(_ number: Int) -> AVAudioPCMBuffer { sound(level: Float(number) / 100) }

private func sound(level: Float) -> AVAudioPCMBuffer {
    let format = AVAudioFormat(standardFormatWithSampleRate: 16_000, channels: 1)!
    let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 1600)!
    buffer.frameLength = 1600
    for index in 0..<1600 { buffer.floatChannelData![0][index] = level }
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
    func hear(level: Float) { input?.receive(sound(level: level)) }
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
