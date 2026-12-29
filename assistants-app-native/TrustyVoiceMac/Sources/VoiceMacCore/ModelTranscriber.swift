import Foundation

/// Hands one recording to `take`, as 16 kHz mono, until the microphone stops or `take` says false.
/// The answer is false when the sound ended by an error.
public typealias SoundReader = @Sendable (_ sound: any Sound, _ take: ([Float]) -> Bool) async -> Bool

/// What one recording left in memory.
private struct HeardSound {
    var samples: [Float] = []
    var isComplete = true
    var isTooLong = false
}

/// The library with the model. It must read only the folder it gets, and never the network.
public protocol Recognizer: Sendable {
    /// Shorter sound is filled up with silence.
    var minimumSamples: Int { get }
    /// Returns when `text` works. The first time, Core ML prepares the model for this Mac.
    func load(from folder: URL) async throws
    func unload() async
    func text(of samples: [Float]) async throws -> String
}

/// Why: Core ML can neither be stopped nor hurried, but Cancel must answer at once.
/// What: a `Transcriber` for a model in files. It loads only checked files, keeps the sound while the user
/// speaks and recognizes it after Stop. A result whose session has ended is dropped.
/// Test: `ModelTranscriberTests`
@MainActor public final class ModelTranscriber: Transcriber {
    enum Failure: Error { case notPrepared }

    /// The sound stays in memory until Stop, so a forgotten recording must end: 60 minutes are 230 MB.
    public nonisolated static let maximumMinutes = 60

    private let store: ModelStore
    private let recognizer: any Recognizer
    private let read: SoundReader
    private let log: any EventLog
    private let maximumSamples: Int
    private var isLoaded = false
    /// False once the user chose another engine; a load that ends later gives its memory back.
    private var isWanted = false
    private var loading: Task<Void, any Error>?
    private var unloading: Task<Void, Never>?
    /// Changes with each begin and cancel.
    private var session = 0
    private var hearing: Task<HeardSound, Never>?
    private var recognizing: Task<String, any Error>?

    public init(store: ModelStore, recognizer: any Recognizer, log: any EventLog,
                maximumSamples: Int = maximumMinutes * 60 * 16_000, read: @escaping SoundReader) {
        self.maximumSamples = maximumSamples
        self.store = store
        self.recognizer = recognizer
        self.log = log
        self.read = read
    }

    public var removableBytes: Int64? { store.manifest.bytes }

    public func removeLeftovers() async { await store.removeLeftovers() }

    public func model() async -> SpeechModel {
        if isLoaded { return .ready }
        return await store.isInstalled() ? .needsPreparing : .needsDownload(bytes: store.manifest.bytes)
    }

    public func download(_ progress: @escaping @MainActor (Double) -> Void) async throws {
        try await store.download { fraction in Task { @MainActor in progress(fraction) } }
    }

    public func prepare() async throws {
        isWanted = true
        while !isLoaded {
            guard isWanted else { throw CancellationError() }
            let task = loading ?? load()
            loading = task
            let result = await task.result
            if loading == task { loading = nil }
            do {
                try result.get()
            } catch is CancellationError where isWanted {
                // The user went to another engine and came back while the old load gave its memory back.
                continue
            }
        }
    }

    private func load() -> Task<Void, any Error> {
        Task { [store, recognizer, unloading] in
            await unloading?.value
            try await recognizer.load(from: store.verified())
            guard isWanted else {
                await recognizer.unload()
                throw CancellationError()
            }
            isLoaded = true
        }
    }

    public func unload() {
        isWanted = false
        guard isLoaded else { return }
        isLoaded = false
        unloading = Task { [recognizer] in await recognizer.unload() }
    }

    public func remove() async throws {
        unload()
        await unloading?.value
        try await store.remove()
    }

    public func begin(_ sound: any Sound, broke: @escaping @MainActor () -> Void) async throws {
        end()
        guard isLoaded else { throw Failure.notPrepared }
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
        let missing = max(recognizer.minimumSamples - heard.samples.count, 0)
        // A long recording is not copied.
        let samples = missing == 0 ? heard.samples : heard.samples + [Float](repeating: 0, count: missing)
        let task = Task.detached(priority: .userInitiated) { [recognizer] in try await recognizer.text(of: samples) }
        recognizing = task
        let result = await task.result
        guard session == mine else { return Transcript(text: "", isComplete: false) }
        recognizing = nil
        do {
            return Transcript(text: try result.get(), isComplete: heard.isComplete, isTooLong: heard.isTooLong)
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
