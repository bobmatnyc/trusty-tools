import Foundation
import Testing
@testable import TrustyVoiceKit

/// Drives a `ConversationCore` on one thread at made-up times. Speech audio has 10 samples per second.
final class ConversationRig: @unchecked Sendable {
    let recognizer = FakeRecognizer()
    var now = Duration.zero
    var latency = VoiceLatency()
    var output = VoiceOutput()
    private(set) var events: [ConversationEvent] = []
    private(set) var commands: [ConversationCore.Command] = []
    private(set) var core: ConversationCore!
    private(set) var reply = UUID()
    /// The part requested last, also after `forget`.
    private var lastPart: UUID?

    init(turnSilence: Duration = VoiceConversation.defaultTurnSilence, phrase: WakePhrase? = nil,
         keepsReply: @escaping @Sendable (String) -> Bool = { _ in false }) {
        core = ConversationCore(now: .zero, sampleRate: 10, recognizer: recognizer, turnSilence: turnSilence,
                                phrase: phrase, keepsReply: keepsReply,
                                output: { [weak self] in self?.output ?? VoiceOutput() }, latency: { [weak self] in self?.latency ?? VoiceLatency() }) { [weak self] id, event in
            guard let self else { return }
            core.recognized(id, event, at: now)
            collect()
        }
    }

    var request: FakeRequest { recognizer.lastRequest }
    var turns: [VoiceTurn] {
        events.compactMap { if case .turn(let turn) = $0 { turn } else { nil } }
    }
    var replyEnds: [ReplyOutcome.End] {
        events.compactMap { if case .replyEnded(let outcome) = $0 { outcome.end } else { nil } }
    }
    var outcome: ConversationOutcome? {
        if case .ended(let outcome) = events.last { outcome } else { nil }
    }
    /// The texts requested from the speech source.
    var fetched: [String] {
        commands.compactMap { if case .fetch(_, let text) = $0 { text } else { nil } }
    }
    private var part: UUID {
        if let lastPart { return lastPart }
        Issue.record("no part of a reply was requested")
        return UUID()
    }

    func forget() {
        events = []
        commands = []
    }

    func forgetEvents() { events = [] }

    func perform(_ work: (ConversationCore) throws -> Void) rethrows {
        try work(core)
        collect()
    }
    /// Opens the microphone and lets a loud sound arrive.
    func listen() {
        perform { $0.authorized(at: now); $0.opened(at: now) }
        hear(1)
    }
    /// Each sound is 0.1 s long and ends now. From 1 it is loud, from 2 it counts as a voice in a reply.
    func hear(_ number: Int) { hear(sound(number)) }
    func hear(_ samples: [Float]) { perform { $0.heard(.samples(samples), at: now) } }
    /// Moves the time without a tick.
    func move(to seconds: Double) { now = .milliseconds(Int((seconds * 1_000).rounded())) }
    func tick(at seconds: Double) {
        move(to: seconds)
        perform { $0.tick(at: now) }
    }

    func speak(_ parts: String...) throws {
        try perform { core in
            reply = try core.beginReply()
            for part in parts { core.offer(part, to: reply, at: now) }
            core.closeReply(reply, at: now)
        }
    }
    /// The source delivers `count` samples for the part requested last.
    func audio(_ count: Int = 10) {
        perform { $0.speech(Array(repeating: 0.5, count: count), for: part, at: now) }
    }
    func partEnds(_ error: (any Error)? = nil) { perform { $0.speechEnded(part, error: error, at: now) } }
    func played(_ count: Int = 10, wasHeard: Bool = true) {
        perform { $0.played(count, of: reply, wasHeard: wasHeard, at: now) }
    }
    /// Speaks one part and has all its audio queued.
    func startReply(_ text: String) throws {
        try speak(text)
        audio()
        partEnds()
    }

    private func collect() {
        // `MicrophoneReportTests` covers the microphone reports.
        events += core.takeEvents().filter { $0.microphone == nil }
        let new = core.takeCommands()
        for case .fetch(let id, _) in new { lastPart = id }
        commands += new
    }
}
