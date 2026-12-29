import Foundation
import Observation
import TrustyVoiceKit
import os

/// Why: with Marin the text of the answers goes to OpenAI, so nothing may be asked of her before the user has said yes.
/// What: the user's word, kept in the app's settings. Nil until the question is answered. The switch on the page
/// "Your Mac" changes it at any time. Also how Marin reads, in the same place.
/// Test: `nothingIsAskedOfMarinBeforeTheYes`, `theQuestionIsAskedOnceAndSaysWhereTheTextGoes`, `theValuesSurviveARestart`
@MainActor @Observable
final class MarinSetting {
    nonisolated static let key = "speaksWithMarin"
    static let title = "Use the Marin voice?"
    static let text = "Marin is an AI voice from OpenAI, not a person. To make it, your Mac sends the text of your assistant's answers to OpenAI. "
        + "Your own voice stays on this device. If you choose the Apple voice, it speaks on this device instead. "
        + "The app never changes the voice by itself. You can change it under Your Mac."
    static let yes = "Use Marin"
    static let no = "Use the Apple voice"

    private var answer: Bool?
    private var values: MarinControls
    @ObservationIgnored private let defaults: UserDefaults

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        answer = defaults.object(forKey: Self.key) as? Bool
        values = .saved(in: defaults)
    }

    var mustAsk: Bool { answer == nil }
    var isOn: Bool {
        get { answer == true }
        set {
            answer = newValue
            defaults.set(newValue, forKey: Self.key)
        }
    }
    /// A change counts from the next answer on.
    var controls: MarinControls {
        get { values }
        set {
            values = newValue
            newValue.save(in: defaults)
        }
    }
}

/// Why: the user chose the voice, so no other one may speak in its place, and no answer may be heard twice.
/// What: the one voice of the conversation, as the user chose it for the answer in `takes`. For Marin the answer comes
/// as one part and is one request. Without a sound from her within `patience` it ends with a `MarinProblem`, and nothing
/// speaks. A request that the app itself closed throws `CancellationError`. An end after her first sound that is not whole
/// throws `PartNotSpoken`. A part that nobody chose a voice for is silent too. The end of the reading closes the request,
/// and the next request starts only after that, because the Mac has two places for all devices.
/// Test: `AnswerVoiceTests`
final class AnswerVoice: SpeechSource {
    /// Some of the answer was heard, and the rest will not be.
    struct PartNotSpoken: LocalizedError {
        var errorDescription: String? { Message.partNote }
    }
    /// The part is not the answer that the app announced.
    struct NotSpoken: LocalizedError {
        var errorDescription: String? { "The voice made no sound." }
    }
    /// Gets the text, whether the user still allows it, and where the sound goes.
    typealias Marin = @Sendable (String, @escaping MarinClient.Allowed, @escaping MarinClient.Receive) async throws -> Void

    /// The longest wait for Marin's first sound. It rests on few measurements, so change it only here.
    static let patience = Duration.seconds(6)
    /// Both voices make 24 kHz.
    let sampleRate = 24_000.0
    private let apple: any SpeechSource
    private let marin: Marin
    private let prepare: @Sendable () async -> Void
    private let patience: Duration
    private let retryPause: Duration

    private enum Speaker: Equatable {
        case nobody, apple
        /// Only for a part that is exactly this text, and only once.
        case marin(String)
    }
    private struct State {
        var speaker = Speaker.nobody
        var stillAllowed: MarinClient.Allowed = { false }
        var request: Task<Void, any Error>?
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

    /// `controls` is read for each request.
    convenience init(apple: any SpeechSource, link: AssistantLink, controls: @escaping @Sendable () -> MarinControls = { .today }) {
        self.init(apple: apple, marin: { try await link.speak($0, with: controls(), receive: $2, isAllowed: $1) }, prepare: {
            // Before the answer is there, so that its voice need not wait.
            if controls() != .today { await link.askVoiceOffer() }
            await link.warmVoice()
        })
    }

    /// Call it when a turn is sent: her first sound then comes sooner.
    func warm() { Task { await prepare() } }

    /// Call it before the parts of an answer. True: Marin speaks it, and it must come as one part. False: the user chose
    /// the Apple voice, which takes it sentence by sentence. Throws `MarinProblem.tooLong`: no voice may get it.
    /// `stillAllowed` is asked again before a second request and after a wait for the Mac's settings.
    func takes(_ text: String, isAllowed: Bool, stillAllowed: @escaping @Sendable () async -> Bool) throws -> Bool {
        // So a text that does not fit leaves no voice behind.
        state.withLock { $0.speaker = .nobody }
        if isAllowed { _ = try MarinClient.body(for: text) }
        state.withLock {
            $0.speaker = isAllowed ? .marin(text) : .apple
            $0.stillAllowed = stillAllowed
        }
        return isAllowed
    }

    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
        let speaker = state.withLock { state in
            defer { if state.speaker != .apple { state.speaker = .nobody } }
            return state.speaker
        }
        if speaker == .apple { return apple.audio(for: text) }
        guard speaker == .marin(text) else { return AsyncThrowingStream { $0.finish(throwing: NotSpoken()) } }
        let (stream, output) = AsyncThrowingStream.makeStream(of: [Float].self, throwing: (any Error).self)
        let work = Task { await speak(text, output) }
        output.onTermination = { _ in work.cancel() }
        return stream
    }

    /// Whether her sound may still come. Whoever changes it first decides whether she is heard.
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
        case (.shut, _): output.finish(throwing: MarinProblem.late)
        // The app ended the session: it is locked, or it left the screen.
        case (.waiting, .failure(let error as CancellationError)): output.finish(throwing: error)
        case (.waiting, .success): output.finish(throwing: MarinProblem.broken)
        case (.waiting, .failure(let error)): output.finish(throwing: MarinProblem(error))
        }
    }

    /// One request at a time. When the Mac is busy, it tries once more, if the user still allows it;
    /// `patience` counts from the first try.
    private func begin(_ text: String, _ receive: @escaping MarinClient.Receive) -> Task<Void, any Error> {
        state.withLock { state in
            let task = Task { [earlier = state.request, stillAllowed = state.stillAllowed, marin, retryPause] in
                earlier?.cancel()
                _ = await earlier?.result
                try Task.checkCancellation()
                do { try await marin(text, stillAllowed, receive) } catch MarinProblem.busy {
                    try await Task.sleep(for: retryPause)
                    guard await stillAllowed() else { throw MarinProblem.turnedOff }
                    try await marin(text, stillAllowed, receive)
                }
            }
            state.request = task
            return task
        }
    }
}
