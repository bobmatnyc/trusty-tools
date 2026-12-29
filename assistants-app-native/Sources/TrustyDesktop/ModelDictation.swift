import Foundation

/// The limits of a dictation with a speech model. Tests use short ones.
struct DictationLimits: Sendable {
    /// The samples stay in memory; ten minutes are 38 MB.
    var recording: Duration = .seconds(600)
    /// How long a message waits for its last words before it is held back.
    var sending: Duration = .seconds(10)
    /// How long a recognition may take, on top of the length of the recording.
    var recognition: Duration = .seconds(30)

    var recordingNote: String {
        let length = recording.formatted(.units(allowed: [.minutes, .seconds], width: .wide))
        return "Dictation stopped after \(length), the longest recording."
    }

    static let sendingNote = "The last words are still being recognized, so the message was not sent. Send it when they are in the box."
}

/// Why: a model gives no partial words, so only the sound level can end a dictation after a pause (#14631).
/// What: true once a voice was heard and then nothing for `DesktopDictation.endOfTurn`. A click or a cough
/// is too short to count as a voice. Asked every 50 ms.
/// Test: `testSilenceEndsARecordingOnlyAfterAVoice`.
@MainActor struct SilenceStop {
    private var last: ContinuousClock.Instant?
    private var checksWithVoice = 0

    mutating func ended(voice: ContinuousClock.Instant?, now: ContinuousClock.Instant) -> Bool {
        if let voice, voice != last {
            last = voice
            checksWithVoice += 1
        }
        guard checksWithVoice >= 4, let last else { return false }
        return last.duration(to: now) >= DesktopDictation.endOfTurn
    }
}

struct TooSlow: Error {}

/// Runs `work` and stops waiting for it after `limit`; Core ML cannot be interrupted, so it may end later, unheard.
@MainActor func withinLimit<Value: Sendable>(_ limit: Duration,
                                             _ work: @escaping @MainActor () async throws -> Value) async throws -> Value {
    let (answers, writer) = AsyncThrowingStream<Value, any Error>.makeStream()
    let job = Task {
        do {
            writer.yield(try await work())
            writer.finish()
        } catch { writer.finish(throwing: error) }
    }
    let clock = Task {
        do { try await Task.sleep(for: limit) } catch { return }
        writer.finish(throwing: TooSlow())
    }
    defer { job.cancel(); clock.cancel() }
    for try await answer in answers { return answer }
    throw CancellationError()
}

/// Why: a recognition can take longer than its composer is on screen; its words still belong into the box
/// of their own conversation (#14631).
/// What: one recording on its way to text. It lives until its words are delivered, also when the view is
/// closed, the conversation is changed or a new dictation begins. When the model fails, Apple hears the same
/// samples. A waiting message goes out after the words, or is held back with a reason.
/// Test: `ModelDictationTests`.
@MainActor final class RecordedWords {
    typealias Recognition = @MainActor ([Float]) async throws -> String

    private let deliver: (String) -> Void
    /// Sends the message that waits for these words.
    private var waiting: (() -> Void)?
    private var sendLimit: Task<Void, Never>?
    private var dropped = false
    private(set) var task: Task<Void, Never>?

    init(deliver: @escaping (String) -> Void) { self.deliver = deliver }

    /// `ended` runs before the words are delivered, with what the user must know. The words of `earlier`, an
    /// older recording of the same box, come first. `heard`: there was a voice, so no words are worth a note.
    func start(_ samples: [Float], heard: Bool, model: any SpeechModel, apple: @escaping Recognition, limits: DictationLimits,
               after earlier: Task<Void, Never>?, ended: @escaping (_ note: String?) -> Void) {
        task = Task {
            let (words, note) = await Self.recognize(samples, heard: heard, model: model, apple: apple, limits: limits)
            await earlier?.value
            guard !dropped else { return }
            sendLimit?.cancel()
            let held = words == nil && waiting != nil
            ended(held ? (note ?? "") + " The message was not sent." : note)
            if let words, !words.isEmpty { deliver(words) }
            let message = waiting
            waiting = nil
            if words != nil { message?() }
        }
    }

    /// Runs `action` after the words. When they take longer than `limit`, `late` runs in its place, and the
    /// words still come into the box.
    func send(within limit: Duration, _ action: @escaping () -> Void, late: @escaping () -> Void) {
        waiting = action
        guard sendLimit == nil else { return }
        sendLimit = Task {
            do { try await Task.sleep(for: limit) } catch { return }
            waiting = nil
            sendLimit = nil
            late()
        }
    }

    /// The words are not wanted any more.
    func drop() {
        dropped = true
        waiting = nil
        sendLimit?.cancel()
        task?.cancel()
    }

    /// The words, nil when both engines failed.
    private static func recognize(_ samples: [Float], heard: Bool, model: any SpeechModel, apple: @escaping Recognition,
                                  limits: DictationLimits) async -> (words: String?, note: String?) {
        guard !samples.isEmpty else { return ("", nil) }
        let limit = limits.recognition + .seconds(Double(samples.count) / SampleCollector.rate)
        func trimmed(_ text: String) -> String { text.trimmingCharacters(in: .whitespacesAndNewlines) }
        if let words = try? await withinLimit(limit, { try await model.transcribe(samples) }) {
            let text = trimmed(words)
            return (text, text.isEmpty && heard ? "No words were recognized." : nil)
        }
        guard !Task.isCancelled else { return (nil, nil) }
        if let words = try? await withinLimit(limit, { try await apple(samples) }), !trimmed(words).isEmpty {
            return (trimmed(words), "\(model.name) failed, so \(DictationEngine.appleName) wrote this text. Please check it.")
        }
        return (nil, "Dictation failed: neither \(model.name) nor \(DictationEngine.appleName) recognized the recording. Please say it again.")
    }
}
