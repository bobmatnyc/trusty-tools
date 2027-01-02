import Foundation
import os
import Testing
@testable import TrustyVoiceKit
@testable import TrustyVoice

private let path = "/api/speech"

/// Hears nothing but the words that a test gives it.
private final class ScriptedRecognizer: DictationRecognizer {
    private struct Request: RecognitionRequest {
        let send: @Sendable (RecognitionEvent) -> Void
        func append(_ samples: [Float]) {}
        func endAudio() { send(.ended) }
        func cancel() {}
    }
    private let requests = OSAllocatedUnfairLock(initialState: [Request]())
    var isListening: Bool { requests.withLock { !$0.isEmpty } }
    func say(_ words: String) { requests.withLock { $0.last }?.send(.result(RecognitionResult(text: words))) }
    func requestAccess() async throws {}
    func onDeviceOnly() -> any DictationRecognizer { self }
    func begin(_ receive: @escaping @Sendable (RecognitionEvent) -> Void) throws -> any RecognitionRequest {
        let request = Request(send: receive)
        requests.withLock { $0.append(request) }
        return request
    }
}

/// A microphone in a quiet room, and a player that notes what it gets. With `holds` nothing is ever played to its end.
private final class QuietAudio: VoiceAudio {
    private struct State {
        var output: AsyncStream<DictationAudioEvent>.Continuation?
        var room: Task<Void, Never>?
        var played: [[Float]] = []
        var holds = false
        var level: Float = 0.001
        var held: [@Sendable (Bool) -> Void] = []
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    let latency = VoiceLatency()
    let output = VoiceOutput()
    var played: [Float] { state.withLock { $0.played.flatMap { $0 } } }
    func hold() { state.withLock { $0.holds = true } }
    /// Someone speaks in the room. A quiet room has a signal too, but under every limit for a voice (the lowest is 0.003).
    /// A loud one keeps the turn open.
    func speakUp(_ isLoud: Bool) { state.withLock { $0.level = isLoud ? 0.1 : 0.001 } }
    /// What was held has now been played to its end.
    func release() {
        let held = state.withLock { state in
            defer { (state.holds, state.held) = (false, []) }
            return state.held
        }
        for done in held { done(true) }
    }

    func requestAccess() async -> Bool { true }
    func start() async throws -> AsyncStream<DictationAudioEvent> {
        let (stream, output) = AsyncStream.makeStream(of: DictationAudioEvent.self)
        let room = Task { [state] in
            while !Task.isCancelled {
                output.yield(.samples(Array(repeating: state.withLock { $0.level }, count: 800)))
                try? await Task.sleep(for: .milliseconds(50))
            }
        }
        state.withLock {
            $0.output = output
            $0.room = room
        }
        return stream
    }
    func stop() async -> (any Error)? {
        let (output, room) = state.withLock { state in
            defer { (state.output, state.room) = (nil, nil) }
            return (state.output, state.room)
        }
        room?.cancel()
        output?.finish()
        return nil
    }
    func play(_ samples: [Float], done: @escaping @Sendable (Bool) -> Void) throws {
        let holds = state.withLock { state in
            state.played.append(samples)
            if state.holds { state.held.append(done) }
            return state.holds
        }
        if !holds { done(true) }
    }
    func pausePlayback() {}
    func resumePlayback() {}
    func stopPlayback() {}
}

private struct OneAnswer: ReplySource {
    let notice = "test"
    let text: String
    func reply(to text: String) async throws -> Reply { Reply(text: self.text) }
}

/// The assistant's answer from the fake Mac. Runs `then` before the voice gets it.
private struct AnswerThen: ReplySource {
    let source: AssistantReplies
    let then: @Sendable () -> Void
    var notice: String { source.notice }
    var lost: LinkError? { source.lost }
    func prepare() async throws { try await source.prepare() }
    func reply(to text: String) async throws -> Reply {
        let reply = try await source.reply(to: text)
        then()
        return reply
    }
}

/// The parts that the other tests take one by one, joined: the screen's model, the package's conversation, the voice, the
/// signed request and the reading of its answer. Only the microphone, the player, the recognizer and the Mac are fakes.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct JoinedVoiceTests {
    private let audio = QuietAudio(), recognizer = ScriptedRecognizer(), apple = FakeApple()
    private let suite = "joined-" + UUID().uuidString

    private func line(_ text: String) -> Data { Data((text + "\n").utf8) }
    /// The samples 0.5 and -0.5.
    private var sound: Data { line(#"{"audio":"\#(Data([0, 64, 0, 192]).base64EncodedString())"}"#) }

    /// Starts, says one turn and returns while the answer is on its way to the voice.
    private func ask(_ rig: Rig, answer: String, from replies: (any ReplySource)? = nil,
                     controls: MarinControls = .today) async throws -> ConversationModel {
        let defaults = try #require(UserDefaults(suiteName: suite))
        let voice = AnswerVoice(apple: apple, link: rig.link, controls: { controls })
        let conversation = VoiceConversation(recognizer: recognizer, speech: voice, audio: audio,
                                             clock: SystemDictationClock(), turnSilence: .milliseconds(100))
        let model = ConversationModel(service: conversation, replies: replies ?? OneAnswer(text: answer), voice: voice,
                                      defaults: defaults)
        model.marin.isOn = true
        model.start()
        try await until { recognizer.isListening && model.activity == .listening }
        recognizer.say("hello")
        try await until { model.messages.count == 2 }
        #expect(model.messages.last?.text == answer)
        return model
    }
    /// Waits up to 10 s, so that a missing end fails the test and does not hang.
    private func soon(_ ready: @MainActor () -> Bool) async -> Bool {
        let end = ContinuousClock.now + .seconds(10)
        while !ready(), ContinuousClock.now < end { await Task.yield() }
        return ready()
    }
    private func isOver(_ model: ConversationModel) -> Bool { model.activity == .listening && !model.isPreparingVoice && !model.isAnswering }
    private func end(_ model: ConversationModel) async {
        await model.stop()
        UserDefaults().removePersistentDomain(forName: suite)
    }

    /// Blanks and line breaks at every place where the package could trim or split the text.
    @Test func oneAnswerArrivesUnchangedAsOneRequest() async throws {
        let rig = try await Rig.paired(), answer = "  One. Two?\n\nThree -- four!  Five.\n"
        rig.mac[path] = .pieces("application/x-ndjson", [sound, sound, line(#"{"done":true}"#)], ends: true)
        let model = try await ask(rig, answer: answer)
        try await until { !audio.played.isEmpty && isOver(model) }
        let bodies = rig.mac.requests.filter { $0.path == path }.map(\.body)
        let sent = try bodies.map { try JSONDecoder().decode([String: String].self, from: $0) }
        #expect(sent == [["text": answer]])
        #expect(audio.played == [0.5, -0.5, 0.5, -0.5])
        #expect(apple.spoken.isEmpty)
        #expect(model.notices.isEmpty)
        #expect(model.messages.map(\.isPartlySpoken) == [false, false])
        await end(model)
    }

    @Test(arguments: [true, false]) func aStopInTheMiddleClosesTheRequest(ofTheReplyOnly isReplyOnly: Bool) async throws {
        let rig = try await Rig.paired()
        rig.mac[path] = .pieces("application/x-ndjson", [sound], ends: false)
        audio.hold()
        let model = try await ask(rig, answer: "One. Two.")
        try await until { model.activity == .speaking && !audio.played.isEmpty }
        #expect(rig.mac.closed(path) == 0)
        if isReplyOnly { await model.stopReply() } else { await model.stop() }
        #expect(await soon { rig.mac.closed(path) == 1 && model.activity == (isReplyOnly ? .listening : .idle) })
        #expect(rig.mac.count(path) == 1)
        #expect(audio.played == [0.5, -0.5])
        #expect(apple.spoken.isEmpty)
        #expect(model.notices.isEmpty)
        #expect(model.messages.map(\.isPartlySpoken) == [false, false])
        await end(model)
    }

    @Test func aBreakAfterTheFirstSoundShowsTheLine() async throws {
        let rig = try await Rig.paired()
        rig.mac[path] = .pieces("application/x-ndjson", [sound, line(#"{"error":"gone"}"#)], ends: true)
        let model = try await ask(rig, answer: "One. Two.")
        try await until { !audio.played.isEmpty && isOver(model) }
        #expect(model.messages.map(\.isPartlySpoken) == [false, true])
        #expect(await soon { model.notices.map(\.again?.title) == ["Play from the start"] })
        #expect(audio.played == [0.5, -0.5])
        try await Task.sleep(for: .milliseconds(200))
        #expect(rig.mac.count(path) == 1, "nothing repeats by itself")
        #expect(apple.spoken.isEmpty)
        #expect(model.microphone.state == .open)
        await end(model)
    }

    /// No voice speaks, listening goes on, and one tap makes one request for the same words.
    @Test(arguments: [404, 429, 503, 0]) func aFailureIsSilentUntilTheTapOnRetry(status: Int) async throws {
        let rig = try await Rig.paired()
        // 0: the Mac answers and OpenAI does not.
        rig.mac[path] = status == 0 ? .pieces("application/x-ndjson", [line(#"{"error":"gone"}"#)], ends: true) : .json(status, "")
        let model = try await ask(rig, answer: "One. Two.")
        #expect(await soon { model.notices.count == 1 && isOver(model) })
        #expect(apple.spoken.isEmpty && audio.played.isEmpty)
        #expect(model.microphone.state == .open)
        #expect(model.messages.last?.text == "One. Two.")
        let before = rig.mac.count(path)
        #expect(before == (status == 429 ? 2 : 1))
        rig.mac[path] = .pieces("application/x-ndjson", [sound, line(#"{"done":true}"#)], ends: true)
        let notice = try #require(model.notices.first)
        #expect(notice.again?.title == "Retry")
        await model.speakAgain(notice)
        #expect(await soon { audio.played == [0.5, -0.5] && isOver(model) })
        #expect(rig.mac.count(path) == before + 1)
        #expect(model.messages.count == 2 && model.notices.isEmpty)
        #expect(apple.spoken.isEmpty)
        await end(model)
    }

    /// The user speaks over Marin. Her request ends, and the same words start the next turn.
    @Test func anInterruptionClosesTheRequestAndListeningGoesOn() async throws {
        let rig = try await Rig.paired()
        rig.mac[path] = .pieces("application/x-ndjson", [sound], ends: false)
        audio.hold()
        let model = try await ask(rig, answer: "One. Two.")
        try await until { model.activity == .speaking && !audio.played.isEmpty }
        audio.speakUp(true)
        #expect(await soon { model.activity == .replyPaused })
        #expect(rig.mac.closed(path) == 0)
        recognizer.say("please wait a moment")
        #expect(await soon { rig.mac.closed(path) == 1 && model.activity == .listening && model.liveText == "please wait a moment" })
        #expect(model.microphone.state == .open)
        #expect(apple.spoken.isEmpty && model.notices.isEmpty)
        audio.speakUp(false)
        #expect(await soon { model.messages.count + model.drafts.count > 2 }, "the words become a turn")
        await end(model)
    }

    /// The second turn would wait for the same question again. A question that comes late is waited for.
    @Test func laterTurnsDoNotAskAMacThatDidNotAnswer() async throws {
        let rig = try await Rig.paired(), question = "/api/speech/controls"
        rig.mac[question] = .json(503, "")
        rig.mac[path] = .pieces("application/x-ndjson", [sound, line(#"{"done":true}"#)], ends: true)
        let model = try await ask(rig, answer: "One.", controls: MarinControls(pace: 110))
        #expect(await soon { rig.mac.count(path) == 1 && isOver(model) })
        let card = Draft(text: "again")
        model.drafts = [card]
        await model.send(card.id)
        #expect(await soon { rig.mac.count(path) == 2 && isOver(model) })
        let end = ContinuousClock.now + .milliseconds(500)
        while rig.mac.count(question) == 1, ContinuousClock.now < end { await Task.yield() }
        #expect(rig.mac.count(question) == 1)
        let bodies = rig.mac.requests.filter { $0.path == path }.map(\.body), today = try MarinClient.body(for: "One.")
        #expect(bodies == [today, today])
        #expect(model.notices.isEmpty)
        await self.end(model)
    }

    enum Ending: CaseIterable { case signIn, gateway }

    /// The Mac still gave the answer. Then the sign-in is over, or the gateway refuses the request for the voice. No other
    /// voice speaks, and listening ends at once. Retry unlocks, listens again and plays the answer.
    @Test(arguments: Ending.allCases) func anEndedSessionClosesTheMicrophoneAndRetryOpensItAgain(ending: Ending) async throws {
        let wall = OSAllocatedUnfairLock(initialState: Date(timeIntervalSince1970: 1_000_000))
        let rig = Rig(clock: SignInClock(continuous: { 0 }, wall: { wall.withLock { $0 } }))
        await rig.pair()
        try #require(rig.link.phase == .ready)
        rig.mac[path] = .json(401, "")
        let model = try await ask(rig, answer: "It is noon.", from: AnswerThen(source: AssistantReplies(link: rig.link)) {
            if ending == .signIn { wall.withLock { $0 += SignInWindow.cap } }
        })
        #expect(await soon { model.microphone.state == .closed })
        #expect(rig.link.phase == .locked)
        #expect(rig.mac.count(path) == (ending == .gateway ? 1 : 0))
        #expect(apple.spoken.isEmpty && audio.played.isEmpty)
        #expect(model.notices.map(\.text) == ["Marin did not speak this answer. The session with your Mac has ended. Retry unlocks it and starts the conversation again."])
        rig.mac[path] = .pieces("application/x-ndjson", [sound, line(#"{"done":true}"#)], ends: true)
        let notice = try #require(model.notices.first)
        #expect(notice.again?.title == "Retry")
        await model.speakAgain(notice)
        #expect(await soon { audio.played == [0.5, -0.5] && isOver(model) })
        #expect(model.microphone.state == .open && rig.link.phase == .ready)
        #expect(rig.mac.count(FakeMac.turnPath) == 1, "the assistant gets no new turn")
        #expect(apple.spoken.isEmpty && model.notices.isEmpty && model.drafts.isEmpty)
        await end(model)
    }

    /// The lock closes the request and the microphone, and that is no failure of the Mac.
    @Test func aLockWhileTheAnswerIsPreparedIsNoFailure() async throws {
        let rig = try await Rig.paired()
        rig.mac[path] = .silence
        let model = try await ask(rig, answer: "It is noon.", from: AssistantReplies(link: rig.link))
        try await until { rig.mac.count(path) == 1 && model.isPreparingVoice }
        rig.link.lock()
        #expect(await soon { model.microphone.state == .closed && rig.mac.closed(path) == 1 })
        // Another message or another voice would come a little later.
        try await Task.sleep(for: .milliseconds(200))
        #expect(apple.spoken.isEmpty)
        #expect(audio.played.isEmpty)
        #expect(model.notices.map(\.text) == [ConversationModel.lockedText])
        #expect(model.notices.first?.again == nil)
        #expect(model.messages.map(\.isPartlySpoken) == [false, false])
        #expect(model.messages.last?.text == "It is noon.")
        await end(model)
    }
}
