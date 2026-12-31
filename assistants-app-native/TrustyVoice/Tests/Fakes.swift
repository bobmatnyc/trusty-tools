import Foundation
import os
import TrustyVoiceKit
@testable import TrustyVoice

struct Refusal: LocalizedError {
    var errorDescription: String? { "Refused" }
}

/// Counts calls and plays the package's events. `stop` ends the run with `outcome`.
final class FakeStream<Event: Sendable>: @unchecked Sendable {
    private struct State {
        var output: AsyncStream<Event>.Continuation?
        var starts = 0, stops = 0
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    // Set before use.
    var refusal: (any Error)?
    var ended: Event?

    var starts: Int { state.withLock { $0.starts } }
    var stops: Int { state.withLock { $0.stops } }

    func start() throws -> AsyncStream<Event> {
        if let refusal { throw refusal }
        let (stream, output) = AsyncStream.makeStream(of: Event.self)
        state.withLock {
            $0.output = output
            $0.starts += 1
        }
        return stream
    }
    func send(_ event: Event) { _ = state.withLock { $0.output }?.yield(event) }
    /// Ends the stream after `last`, if there is a stream.
    func finish(_ last: Event?) {
        let output = state.withLock { state in
            defer { state.output = nil }
            return state.output
        }
        if let last { output?.yield(last) }
        output?.finish()
    }
    func stop() {
        state.withLock { $0.stops += 1 }
        finish(ended)
    }
}

struct FakeDictation: DictationService {
    let stream = FakeStream<DictationEvent>()
    init() { stream.ended = .ended(.init(text: "", error: nil, isComplete: true, releaseError: nil)) }
    func start() async throws -> AsyncStream<DictationEvent> { try stream.start() }
    func stop() async -> DictationOutcome? {
        stream.stop()
        return nil
    }
}

final class FakeConversation: ConversationService, @unchecked Sendable {
    let stream = FakeStream<ConversationEvent>()
    private let calls = OSAllocatedUnfairLock(initialState: (spoken: [String](), silenced: 0))
    private let lost = OSAllocatedUnfairLock(initialState: false)
    /// The package's run is over, and its `ended` has not come: the microphone is still closing.
    var isLost: Bool {
        get { lost.withLock { $0 } }
        set { lost.withLock { $0 = newValue } }
    }
    var isRunning: Bool { !isLost }
    private let waits = OSAllocatedUnfairLock(initialState: false)
    /// The package waits for the wake phrase, so it refuses a reply.
    var isWaiting: Bool {
        get { waits.withLock { $0 } }
        set { waits.withLock { $0 = newValue } }
    }
    private let holds = OSAllocatedUnfairLock(initialState: false)
    /// While true, `speak` has the text and does not return.
    var isSpeakHeld: Bool {
        get { holds.withLock { $0 } }
        set { holds.withLock { $0 = newValue } }
    }
    // Set before use.
    var speakRefusal: (any Error)?
    init() { stream.ended = .ended(.init(error: nil, releaseError: nil)) }

    var spoken: [String] { calls.withLock { $0.spoken } }
    var silenced: Int { calls.withLock { $0.silenced } }

    private let phrase = OSAllocatedUnfairLock<WakePhrase?>(initialState: nil)
    /// What the last start waits for.
    var awaited: WakePhrase? { phrase.withLock { $0 } }
    func start(waitingFor phrase: WakePhrase?) async throws -> AsyncStream<ConversationEvent> {
        self.phrase.withLock { $0 = phrase }
        return try stream.start()
    }
    func speak(_ text: String) async throws {
        if isLost || isWaiting { throw ConversationError.notRunning }
        if let speakRefusal { throw speakRefusal }
        calls.withLock { $0.spoken.append(text) }
        while isSpeakHeld { await Task.yield() }
    }
    private let parts = OSAllocatedUnfairLock(initialState: [String]())
    /// The answers that came as one part. They are in `spoken` too.
    var whole: [String] { parts.withLock { $0 } }
    func speakWhole(_ text: String) async throws {
        parts.withLock { $0.append(text) }
        try await speak(text)
    }
    func stopReply() async { calls.withLock { $0.silenced += 1 } }
    func stop() async -> ConversationOutcome? {
        stream.stop()
        return nil
    }
}

/// Notes what it was asked, which is everything that was sent.
final class FakeReplies: ReplySource, @unchecked Sendable {
    let notice = "test"
    private let asked = OSAllocatedUnfairLock(initialState: [String]())
    private let held = OSAllocatedUnfairLock(initialState: false)
    private let given = OSAllocatedUnfairLock(initialState: [String]())
    /// The turns whose task was cancelled while they were held.
    var cancelled: [String] { given.withLock { $0 } }
    /// The only turns that `isHeld` holds. Nil holds all. Set before use.
    var holdsOnly: Set<String>?
    /// While true, no answer comes, also after a cancellation.
    var isHeld: Bool {
        get { held.withLock { $0 } }
        set { held.withLock { $0 = newValue } }
    }
    // Set before use.
    var refusal: (any Error)?
    /// The turns that get no answer.
    var refused: Set<String> = []
    var sent: [String] { asked.withLock { $0 } }
    func reply(to text: String) async throws -> Reply {
        asked.withLock { $0.append(text) }
        var isNoted = false
        while isHeld, holdsOnly?.contains(text) ?? true {
            if Task.isCancelled, !isNoted {
                given.withLock { $0.append(text) }
                isNoted = true
            }
            await Task.yield()
        }
        if let refusal { throw refusal }
        if refused.contains(text) { throw Refusal() }
        return Reply(text: "re: \(text)")
    }
}

/// A value that a closure of the main actor may change.
@MainActor final class Box<Value> {
    var value: Value
    init(_ value: Value) { self.value = value }
}

/// Lets the main actor work until `ready`. The suites have a time limit.
@MainActor func until(_ ready: @MainActor () -> Bool) async throws {
    while !ready() {
        try Task.checkCancellation()
        await Task.yield()
    }
}
