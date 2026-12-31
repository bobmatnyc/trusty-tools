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
        var held: [@Sendable (Bool) -> Void] = []
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    let latency = VoiceLatency()
    let output = VoiceOutput()
    var played: [Float] { state.withLock { $0.played.flatMap { $0 } } }
    func hold() { state.withLock { $0.holds = true } }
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
        let room = Task {
            while !Task.isCancelled {
                // A signal, but under every limit for a voice (the lowest is 0.003): a loud sound would keep the turn open.
                output.yield(.samples(Array(repeating: 0.001, count: 800)))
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
    private func ask(_ rig: Rig, answer: String, from replies: (any ReplySource)? = nil) async throws -> ConversationModel {
        let defaults = try #require(UserDefaults(suiteName: suite))
        let voice = AnswerVoice(apple: apple, link: rig.link)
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
        try await until { rig.mac.closed(path) == 1 && model.activity == (isReplyOnly ? .listening : .idle) }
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
        #expect(audio.played == [0.5, -0.5])
        #expect(rig.mac.count(path) == 1)
        #expect(apple.spoken.isEmpty)
        #expect(model.notices.isEmpty)
        await end(model)
    }

    enum Ending: CaseIterable { case signIn, gateway }

    /// The Mac still gave the answer. Then the sign-in is over, or the gateway refuses the request for the voice.
    @Test(arguments: Ending.allCases) func anEndedSessionClosesTheMicrophoneAfterTheAnswer(ending: Ending) async throws {
        let wall = OSAllocatedUnfairLock(initialState: Date(timeIntervalSince1970: 1_000_000))
        let rig = Rig(clock: SignInClock(continuous: { 0 }, wall: { wall.withLock { $0 } }))
        await rig.pair()
        try #require(rig.link.phase == .ready)
        rig.mac[path] = .json(401, "")
        // The request that gets a connection ready goes its own way, so it does not count.
        func sent() -> [String] { rig.mac.requests.map(\.path).filter { $0 != "/api/speech/prepare" } }
        audio.hold()
        let model = try await ask(rig, answer: "It is noon.", from: AnswerThen(source: AssistantReplies(link: rig.link)) {
            if ending == .signIn { wall.withLock { $0 += SignInWindow.cap } }
        })
        try await until { model.activity == .speaking && !model.notices.isEmpty }
        #expect(model.microphone.state == .open, "the Apple voice still speaks")
        #expect(rig.link.phase == .locked)
        let before = sent()
        #expect(before.filter { $0 == path }.count == (ending == .gateway ? 1 : 0))
        audio.release()
        // Not `until`: a missing end fails the test and does not hang.
        let end = ContinuousClock.now + .seconds(10)
        while model.microphone.state.isRunning, ContinuousClock.now < end { await Task.yield() }
        #expect(model.microphone.state == .closed)
        recognizer.say("more")
        try await Task.sleep(for: .milliseconds(200))
        #expect(sent() == before)
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(apple.spoken == ["It is noon."])
        #expect(model.notices.map(\.text) == ["An Apple voice speaks this answer. The session with your Mac has ended. Tap Unlock to start a new one."])
        #expect(model.drafts.isEmpty)
        await self.end(model)
    }

    /// The end of the session closes the request, and that is no failure of the Mac.
    @Test func aLockWhileTheAnswerIsPreparedIsNoFailure() async throws {
        let rig = try await Rig.paired()
        rig.mac[path] = .silence
        let model = try await ask(rig, answer: "One. Two.")
        try await until { rig.mac.count(path) == 1 && model.isPreparingVoice }
        rig.link.lock()
        try await until { !model.isPreparingVoice }
        // A message or an Apple voice would come a little later.
        try await Task.sleep(for: .milliseconds(200))
        #expect(apple.spoken.isEmpty)
        #expect(audio.played.isEmpty)
        #expect(model.notices.isEmpty)
        #expect(model.messages.map(\.isPartlySpoken) == [false, false])
        #expect(model.messages.last?.text == "One. Two.")
        await end(model)
    }
}
