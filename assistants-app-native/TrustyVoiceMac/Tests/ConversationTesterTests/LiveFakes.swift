import Foundation
import Observation
import os
import Testing
import TrustyVoiceKit
@testable import ConversationTester
@testable import VoiceMacCore

/// A conversation without sound. The test sends its events.
final class FakeLiveTalk: LiveTalk, @unchecked Sendable {
    private struct State {
        var output: AsyncStream<ConversationEvent>.Continuation?
        var calls: [String] = []
        var spoken: [String] = []
        var refusal: ConversationError?
        var holdsClose = false
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    let voice: any SpeechSource
    let echo: EchoHandling
    let keepsReply: @Sendable (String) -> Bool

    init(voice: any SpeechSource, echo: EchoHandling, keepsReply: @escaping @Sendable (String) -> Bool) {
        self.voice = voice
        self.echo = echo
        self.keepsReply = keepsReply
    }

    var calls: [String] { state.withLock { $0.calls } }
    /// The parts that the voice got.
    var spoken: [String] { state.withLock { $0.spoken } }
    func refuse(_ error: ConversationError) { state.withLock { $0.refusal = error } }
    func holdClose(_ isHeld: Bool) { state.withLock { $0.holdsClose = isHeld } }

    func send(_ events: ConversationEvent...) { for event in events { state.withLock { $0.output }?.yield(event) } }
    func end(_ outcome: ConversationOutcome = ConversationOutcome()) {
        send(.microphone(isOpen: false), .ended(outcome))
        state.withLock { $0.output }?.finish()
    }

    func start() async throws -> AsyncStream<ConversationEvent> {
        let (stream, output) = AsyncStream.makeStream(of: ConversationEvent.self)
        state.withLock { $0.calls.append("start"); $0.output = output }
        return stream
    }
    func speak(_ parts: AsyncStream<String>) async throws {
        state.withLock { $0.calls.append("speak") }
        if let refusal = state.withLock({ $0.refusal }) { throw refusal }
        Task { [self] in for await part in parts { state.withLock { $0.spoken.append(part) } } }
    }
    func stopReply() async {
        state.withLock { $0.calls.append("stopReply") }
        send(.replyEnded(ReplyOutcome(end: .stopped)))
    }
    /// Ends the run at once, as the kit does.
    func stop() async {
        state.withLock { $0.calls.append("stop") }
        end()
    }
    func waitUntilClosed() async {
        while state.withLock({ $0.holdsClose }) { try? await Task.sleep(for: .milliseconds(1)) }
    }
    func sounds() -> AsyncStream<VoiceSound> { AsyncStream { $0.finish() } }
}

private struct SilentVoice: SpeechSource {
    let sampleRate = 24_000.0
    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> { AsyncThrowingStream { $0.finish() } }
}

@MainActor final class FakeMarin: MarinService {
    var calls: [String] = []
    var refusal: MarinRefusal?
    var idleSeconds = 600
    /// The gateway has not answered the end yet.
    var holdsEnd = false
    private var count = 0

    func start() async throws -> MarinConversation {
        calls.append("start")
        if let refusal { throw refusal }
        count += 1
        return MarinConversation(id: "id-\(count)", idleSeconds: idleSeconds)
    }
    func end(id: String) async -> MarinRefusal? {
        calls.append("end \(id)")
        while holdsEnd { try? await Task.sleep(for: .milliseconds(1)) }
        return nil
    }
    func usage() async throws -> MarinUsage { MarinUsage(day: "2026-12-31", spent: 1, limit: 20, limitReached: false) }
}

/// The test writes the answers. A cancel ends the turn at once.
@MainActor final class FakeAssistant: AssistantTurn {
    let cancelsRunningTurn = true
    private(set) var asked: [String] = []
    private(set) var cancels = 0
    /// The next cancel comes before the post, or the post is refused.
    var losesNext = false
    /// The gateway has not answered the cancel yet.
    var isHeld = false
    private var unsent: String?
    private var output: AsyncThrowingStream<String, any Error>.Continuation?

    func reply(to text: String) -> AsyncThrowingStream<String, any Error> {
        let (stream, output) = AsyncThrowingStream.makeStream(of: String.self, throwing: (any Error).self)
        asked.append(text)
        unsent = nil
        self.output = output
        output.onTermination = { [weak self] reason in
            guard case .cancelled = reason else { return }
            Task { @MainActor in self?.cancelled(text) }
        }
        return stream
    }
    private var isRunning: Bool { output != nil }
    private func cancelled(_ text: String) {
        cancels += 1
        if losesNext { unsent = text; losesNext = false }
        output = nil
    }
    func grow(_ text: String) { output?.yield(text) }
    func finish(_ text: String) {
        output?.yield(text)
        output?.finish()
        output = nil
    }
    func fail(_ problem: LinkProblem) {
        if problem.turn == .notSent { unsent = asked.last }
        output?.finish(throwing: problem)
        output = nil
    }
    func waitUntilIdle() async { while isRunning || isHeld { try? await Task.sleep(for: .milliseconds(1)) } }
    func takeUnsent() -> String? {
        defer { unsent = nil }
        return unsent
    }
}

@MainActor @Observable final class FakeLink: ConversationLink {
    var state = LinkState.ready
    var problem: LinkProblem?
    var address: String? = "mac.example"
    @ObservationIgnored var canUseTouchID = true
    @ObservationIgnored var calls: [String] = []
    @ObservationIgnored let service = FakeMarin()
    @ObservationIgnored var assistants: [FakeAssistant] = []
    @ObservationIgnored var refusal: SpokenTurnRefusal?
    /// Touch ID, the approval or the gateway takes its time.
    @ObservationIgnored var holdsConnection = false
    /// How many calls of `pair` and `unlock` have returned.
    @ObservationIgnored var connections = 0

    func read(code: String) { state = .offered(address: "mac.example") }
    func dropOffer() { calls.append("dropOffer"); state = .unpaired }
    func pair(with address: String) async { calls.append("pair"); await connect(.approving(characters: "AB12")) }
    func unlock() async { calls.append("unlock"); await connect(.opening) }
    /// As the real link: after a lock that came meanwhile, no session opens.
    private func connect(_ step: LinkState) async {
        state = step
        while holdsConnection { try? await Task.sleep(for: .milliseconds(1)) }
        if state == step { state = .ready }
        connections += 1
    }
    func lock() { calls.append("lock"); state = .locked }
    func leave() async {
        calls.append("leave after \(service.calls.last ?? "nothing")")
        state = .locked
    }
    func unpair() { calls.append("unpair"); state = .unpaired }
    func openConversation() async throws -> any AssistantTurn {
        calls.append("open")
        if let refusal { throw refusal }
        let assistant = FakeAssistant()
        assistants.append(assistant)
        return assistant
    }
    let heldWords = ConversationTester.HeldWords(problem: LinkProblem("Say a full sentence.", turn: .notSent, endsListening: false)) {
        ["yes", "no pa-3f9c0a12be"].contains($0.lowercased().trimmingCharacters(in: .punctuationCharacters))
    }
    var marin: any MarinService { service }
    func voice(in ticket: MarinTicket) -> any SpeechSource { SilentVoice() }
    func warmVoice() async {}
}

@MainActor final class LiveRig {
    let desk = MicrophoneDesk()
    let link = FakeLink()
    private(set) var talks: [FakeLiveTalk] = []
    private(set) var model: LiveConversation!
    var talk: FakeLiveTalk { talks[talks.count - 1] }
    var assistant: FakeAssistant { link.assistants[link.assistants.count - 1] }
    var phase: ConversationState.Phase { model.state.phase }
    var texts: [String] { model.state.turns.map(\.text) }
    var marks: [ConversationState.Turn.Mark?] { model.state.turns.map(\.mark) }
    var lastMark: ConversationState.Turn.Mark? { model.state.turns.last?.mark }

    init() {
        model = LiveConversation(desk: desk, link: link) { [unowned self] voice, echo, keepsReply in
            let talk = FakeLiveTalk(voice: voice, echo: echo, keepsReply: keepsReply)
            self.talks.append(talk)
            return talk
        }
    }

    func wait(_ place: SourceLocation = #_sourceLocation, _ isTrue: @MainActor () -> Bool) async {
        for _ in 0..<3_000 {
            if isTrue() { return }
            try? await Task.sleep(for: .milliseconds(1))
        }
        Issue.record("It did not happen.", sourceLocation: place)
    }

    func begin(_ action: ConversationAction = .start) async {
        let count = talks.count
        model.act(action)
        await wait { self.talks.count == count + 1 && self.talk.calls.first == "start" }
        talk.send(.microphone(isOpen: true), .listening)
        await wait { self.phase == .listening }
    }

    /// The user says something, and the pause after it ends the turn.
    func say(_ text: String) { talk.send(.text(text), .turn(VoiceTurn(text: text))) }

    /// A question that has reached the assistant.
    func ask(_ text: String) async {
        let count = assistant.asked.count
        say(text)
        await wait { self.assistant.asked.count == count + 1 }
    }

    /// Marin has said all of it.
    func spoken(_ outcome: ReplyOutcome = ReplyOutcome(end: .finished)) { talk.send(.replyEnded(outcome), .listening) }
}
