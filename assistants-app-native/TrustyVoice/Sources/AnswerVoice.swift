import Foundation
import Observation
import TrustyVoiceKit
import os

/// Why: with Marin the text of the answers goes to OpenAI, so nothing may be asked of her before the user has said yes.
/// What: the user's word, kept in the app's settings. Nil until the question is answered. The switch on the page
/// "Your Mac" changes it at any time.
/// Test: `nothingIsAskedOfMarinBeforeTheYes`, `theQuestionIsAskedOnceAndSaysWhereTheTextGoes`
@MainActor @Observable
final class MarinSetting {
    nonisolated static let key = "speaksWithMarin"
    static let title = "Use the Marin voice?"
    static let text = "Marin is an AI voice from OpenAI, not a person. To make it, your Mac sends the text of your assistant's answers to OpenAI. "
        + "Your own voice stays on this device. Without Marin an Apple voice on this device speaks. You can change this under Your Mac."
    static let yes = "Use Marin"
    static let no = "Use the Apple voice"

    private var answer: Bool?
    @ObservationIgnored private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        answer = defaults.object(forKey: Self.key) as? Bool
    }

    var mustAsk: Bool { answer == nil }
    var isOn: Bool {
        get { answer == true }
        set {
            answer = newValue
            defaults.set(newValue, forKey: Self.key)
        }
    }
}

/// Why: an answer must be heard, also when Marin is away, but never twice and never in two voices at once.
/// What: the one voice of the conversation. An answer that `takes` accepted comes as one part and is one request to
/// Marin. Without a sound from her within `patience` the Apple voice speaks all of it, and `fellBack` hears why.
/// A request that the app itself closed throws `CancellationError`, and nobody speaks.
/// After her first sound the Apple voice stays silent, and an end that is not whole throws `PartNotSpoken`. All
/// other parts go to the Apple voice. The end of the reading closes the request, and the next request starts only after that,
/// because the Mac has two places for all devices.
/// Test: `AnswerVoiceTests`
final class AnswerVoice: SpeechSource {
    /// Some of the answer was heard, and the rest will not be.
    struct PartNotSpoken: LocalizedError {
        var errorDescription: String? { Message.partNote }
    }
    /// Neither voice made a sound.
    struct NotSpoken: LocalizedError {
        var errorDescription: String? { "The voice made no sound." }
    }
    typealias Marin = @Sendable (String, @escaping MarinClient.Receive) async throws -> Void

    static let patience = Duration.seconds(6)
    /// Both voices make 24 kHz.
    let sampleRate = 24_000.0
    private let apple: any SpeechSource
    private let marin: Marin
    private let prepare: @Sendable () async -> Void
    private let patience: Duration
    private let retryPause: Duration

    private struct State {
        var expected: String?
        var request: Task<Void, any Error>?
        var fellBack: @Sendable (MarinProblem) -> Void = { _ in }
    }
    private let state = OSAllocatedUnfairLock(initialState: State())

    init(apple: any SpeechSource, marin: @escaping Marin, prepare: @escaping @Sendable () async -> Void = {},
         patience: Duration = AnswerVoice.patience, retryPause: Duration = .seconds(1)) {
        self.apple = apple
        self.marin = marin
        self.prepare = prepare
        self.patience = patience
        self.retryPause = retryPause
    }

    convenience init(apple: any SpeechSource, link: AssistantLink) {
        self.init(apple: apple, marin: { try await link.speak($0, receive: $1) }, prepare: { await link.warmVoice() })
    }

    func whenFallingBack(_ report: @escaping @Sendable (MarinProblem) -> Void) { state.withLock { $0.fellBack = report } }

    /// Call it when a turn is sent: her first sound then comes sooner.
    func warm() { Task { await prepare() } }

    /// Whether Marin gets the next part, if it is exactly this text. Else speak it sentence by sentence.
    func takes(_ text: String, isAllowed: Bool) -> Bool {
        guard isAllowed else {
            state.withLock { $0.expected = nil }
            return false
        }
        let fits = (try? MarinClient.body(for: text)) != nil
        let report = state.withLock { state in
            state.expected = fits ? text : nil
            return state.fellBack
        }
        if !fits { report(.tooLong) }
        return fits
    }

    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
        let isMarins = state.withLock { state in
            defer { state.expected = nil }
            return state.expected == text
        }
        guard isMarins else { return apple.audio(for: text) }
        let (stream, output) = AsyncThrowingStream.makeStream(of: [Float].self, throwing: (any Error).self)
        let work = Task { await speak(text, output) }
        output.onTermination = { _ in work.cancel() }
        return stream
    }

    /// Whether her sound may still come. Whoever changes it first decides which voice speaks.
    private enum Gate { case waiting, open, shut }

    private func speak(_ text: String, _ output: AsyncThrowingStream<[Float], any Error>.Continuation) async {
        let gate = OSAllocatedUnfairLock(initialState: Gate.waiting)
        let request = begin(text) { samples in
            let isOpen = gate.withLock { gate in
                if gate == .waiting { gate = .open }
                return gate == .open
            }
            if isOpen { output.yield(samples) }
        }
        let timer = Task { [patience] in
            try await Task.sleep(for: patience)
            let isLate = gate.withLock { gate in
                guard gate == .waiting else { return false }
                gate = .shut
                return true
            }
            if isLate { request.cancel() }
        }
        let result = await withTaskCancellationHandler { await request.result } onCancel: { request.cancel() }
        timer.cancel()
        // The answer was stopped, replaced or interrupted.
        guard !Task.isCancelled else { return output.finish() }
        let last = gate.withLock { gate in
            defer { if gate == .waiting { gate = .shut } }
            return gate
        }
        switch (last, result) {
        case (.open, .success): output.finish()
        case (.open, .failure): output.finish(throwing: PartNotSpoken())
        case (.shut, _): await speakWithApple(text, because: .late, output)
        // The app ended the session: it is locked, or it left the screen.
        case (.waiting, .failure(let error as CancellationError)): output.finish(throwing: error)
        case (.waiting, .success): await speakWithApple(text, because: .broken, output)
        case (.waiting, .failure(let error)): await speakWithApple(text, because: MarinProblem(error), output)
        }
    }

    /// One request at a time. When the Mac is busy, it tries once more; `patience` counts from the first try.
    private func begin(_ text: String, _ receive: @escaping MarinClient.Receive) -> Task<Void, any Error> {
        state.withLock { state in
            let task = Task { [earlier = state.request, marin, retryPause] in
                earlier?.cancel()
                _ = await earlier?.result
                try Task.checkCancellation()
                do { try await marin(text, receive) } catch MarinProblem.busy {
                    try await Task.sleep(for: retryPause)
                    try await marin(text, receive)
                }
            }
            state.request = task
            return task
        }
    }

    private func speakWithApple(_ text: String, because problem: MarinProblem,
                                _ output: AsyncThrowingStream<[Float], any Error>.Continuation) async {
        state.withLock { $0.fellBack }(problem)
        var sentences = SpokenText(), wasHeard = false, failure: (any Error)?
        for sentence in sentences.take(text, isFinal: true) where sentence.contains(where: { $0.isLetter || $0.isNumber }) {
            var hasSound = false
            do {
                for try await samples in apple.audio(for: sentence) where !samples.isEmpty {
                    hasSound = true
                    output.yield(samples)
                }
                if !hasSound { failure = NotSpoken() }
            } catch { failure = error }
            wasHeard = wasHeard || hasSound
            guard !Task.isCancelled else { return output.finish() }
            if failure as? SpeechSourceError == .noVoice { break }
        }
        guard let failure else { return output.finish() }
        if wasHeard { return output.finish(throwing: PartNotSpoken()) }
        // A time-out has its own meaning in the package.
        let hasTimedOut = failure as? SpeechSourceError == .timedOut
        output.finish(throwing: hasTimedOut ? NotSpoken() : failure)
    }
}
