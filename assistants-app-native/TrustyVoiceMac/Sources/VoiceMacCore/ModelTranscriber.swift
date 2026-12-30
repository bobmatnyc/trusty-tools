import Foundation
import LocalSpeech

/// Hands one recording to `take`, as 16 kHz mono, until the microphone stops or `take` says false.
/// The answer is false when the sound ended by an error.
public typealias SoundReader = @Sendable (_ sound: any Sound, _ take: ([Float]) -> Bool) async -> Bool

/// What one recording left in memory.
private struct HeardSound {
    var samples: [Float] = []
    var isComplete = true
    var isTooLong = false
}

/// Why: Core ML can neither be stopped nor hurried, but Cancel must answer at once.
/// What: a `Transcriber` for a model in files. `ModelEngine` loads it; this keeps the sound while the user
/// speaks and recognizes it after Stop. A result whose session has ended is dropped.
/// Test: `ModelTranscriberTests`
@MainActor public final class ModelTranscriber: Transcriber {
    enum Failure: Error { case notPrepared }

    /// The sound stays in memory until Stop, so a forgotten recording must end: 60 minutes are 230 MB.
    public nonisolated static let maximumMinutes = 60

    private let store: ModelStore
    /// Also for the live text of a meeting, so that the model is in memory once.
    public let engine: ModelEngine
    private let read: SoundReader
    private let log: any EventLog
    private let maximumSamples: Int
    private let knowsLanguage: Bool
    /// The app wants the model for dictation. A meeting can have loaded it too, and gives it back after its end.
    private var isPrepared = false
    private var prepares = 0
    /// Changes with each begin and cancel.
    private var session = 0
    private var hearing: Task<HeardSound, Never>?
    private var recognizing: Task<Recognition, any Error>?

    /// `knowsLanguage` is false when the model does not know the language of the Mac.
    public init(store: ModelStore, recognizer: any Recognizer, log: any EventLog, knowsLanguage: Bool = true,
                maximumSamples: Int = maximumMinutes * 60 * 16_000, read: @escaping SoundReader) {
        self.maximumSamples = maximumSamples
        self.knowsLanguage = knowsLanguage
        self.store = store
        engine = ModelEngine(store: store, recognizer: recognizer)
        self.log = log
        self.read = read
    }

    public var removableBytes: Int64? { store.manifest.bytes }

    public func removeLeftovers() async { await store.removeLeftovers() }

    public func model() async -> SpeechModel {
        guard knowsLanguage else { return .unsupported }
        await engine.refresh()
        return switch engine.state {
        // Loaded for a meeting only: `prepare` must say that it stays.
        case .ready: isPrepared ? .ready : .needsPreparing
        case .downloaded, .preparing: .needsPreparing
        default: .needsDownload(bytes: store.manifest.bytes)
        }
    }

    /// Straight from the store: the controller shows the progress, and a new download may start while a cancelled one ends.
    public func download(_ progress: @escaping @MainActor (Double) -> Void) async throws {
        try await store.download { fraction in Task { @MainActor in progress(fraction) } }
    }

    public func prepare() async throws {
        isPrepared = true
        prepares += 1
        let mine = prepares
        do {
            try await engine.prepare()
        } catch {
            // Refused or failed. A newer call speaks for itself.
            if prepares == mine { isPrepared = false }
            throw error
        }
    }

    public func unload() {
        isPrepared = false
        engine.release()
    }

    public func remove() async throws {
        isPrepared = false
        try await engine.remove()
    }

    public func begin(_ sound: any Sound, broke: @escaping @MainActor () -> Void) async throws {
        end()
        guard isPrepared, engine.state == .ready else { throw Failure.notPrepared }
        hearing = Task.detached(priority: .userInitiated) { [read, maximumSamples] in
            var heard = HeardSound()
            let hasEnded = await read(sound) { new in
                heard.samples += new.prefix(max(maximumSamples - heard.samples.count, 0))
                heard.isTooLong = heard.samples.count >= maximumSamples
                return !heard.isTooLong
            }
            heard.isComplete = hasEnded && !heard.isTooLong
            if !heard.isComplete, !Task.isCancelled { await broke() }
            return heard
        }
    }

    public func finish() async -> Transcript {
        let mine = session
        guard let heard = await hearing?.value, session == mine else { return Transcript(text: "", isComplete: false) }
        hearing = nil
        guard !heard.samples.isEmpty else { return Transcript(text: "", isComplete: heard.isComplete) }
        let task = Task { [engine] in try await engine.recognition(of: heard.samples) }
        recognizing = task
        let result = await task.result
        guard session == mine else { return Transcript(text: "", isComplete: false) }
        recognizing = nil
        do {
            let found = try result.get()
            return Transcript(text: found.text, isComplete: heard.isComplete, isTooLong: heard.isTooLong,
                              isUncertain: found.isUncertain, mayMissWords: found.mayMissWords, doubts: found.doubts,
                              numbers: found.numbers)
        } catch {
            log.note(.recognitionFailed(code: (error as NSError).code))
            return Transcript(text: "", isComplete: false)
        }
    }

    /// Does not wait for Core ML, which may compute a little longer.
    @discardableResult public func cancel() -> Task<Void, Never> {
        end()
        return Task {}
    }

    private func end() {
        session += 1
        hearing?.cancel()
        hearing = nil
        recognizing?.cancel()
        recognizing = nil
    }
}

extension ModelTranscriber {
    /// Without a manifest, which refuses a wrong list of files, the engine says so. It never becomes another engine.
    public static func engine(with manifest: ModelManifest?, in directory: URL, recognizer: any Recognizer, log: any EventLog,
                              knowsLanguage: Bool, read: @escaping SoundReader) -> any Transcriber {
        guard let manifest else { return EngineWithoutFiles() }
        return ModelTranscriber(store: ModelStore(manifest, in: directory, host: HuggingFaceHost()), recognizer: recognizer,
                                log: log, knowsLanguage: knowsLanguage, read: read)
    }
}

/// `prepare` is the first thing the app asks of a chosen engine, so its error is what the user reads.
/// Test: `aWrongListOfFilesIsSaidAndUsesNoOtherEngine`
@MainActor final class EngineWithoutFiles: Transcriber {
    struct Failure: Error {}

    func model() async -> SpeechModel { .needsPreparing }
    func download(_ progress: @escaping @MainActor (Double) -> Void) async throws { throw Failure() }
    func prepare() async throws { throw Failure() }
    func begin(_ sound: any Sound, broke: @escaping @MainActor () -> Void) async throws { throw Failure() }
    func finish() async -> Transcript { Transcript(text: "", isComplete: false) }
    @discardableResult func cancel() -> Task<Void, Never> { Task {} }
}
