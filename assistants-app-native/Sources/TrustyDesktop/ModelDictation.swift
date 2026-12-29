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

/// The words of one complete recording. When the model fails, Apple hears the same samples (#14631).
/// Test: `ModelDictationTests`.
@MainActor struct ModelRecognition {
    typealias Recognize = @MainActor ([Float]) async throws -> String
    let model: any SpeechModel
    let apple: Recognize
    /// For each of the two, on top of the length of the recording.
    let limit: Duration

    /// `heard`: there was a voice, so an empty text is worth a note.
    func outcome(of samples: [Float], heard: Bool) async -> RecordingOutcome {
        guard !samples.isEmpty else { return ("", nil) }
        let allowed = limit + .seconds(Double(samples.count) / SampleCollector.rate)
        func trimmed(_ text: String) -> String { text.trimmingCharacters(in: .whitespacesAndNewlines) }
        if let words = try? await withinLimit(allowed, { try await model.transcribe(samples) }) {
            let text = trimmed(words)
            return (text, text.isEmpty && heard ? "No words were recognized." : nil)
        }
        guard !Task.isCancelled else { return (nil, nil) }
        if let words = try? await withinLimit(allowed, { try await apple(samples) }), !trimmed(words).isEmpty {
            return (trimmed(words), "\(model.name) failed, so \(DictationEngine.appleName) wrote this text. Please check it.")
        }
        return (nil, "Dictation failed: neither \(model.name) nor \(DictationEngine.appleName) recognized the recording. Please say it again.")
    }
}
