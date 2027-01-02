import Foundation
import Observation

/// Why: loading, leaving and cancelling cross each other, and an app needs one true state to show.
/// What: the `SpeechEngine` with real files: a `ModelStore` for them and a `Recognizer` for the sound. It loads only
/// checked files. Core ML can neither be stopped nor hurried, so a `release` during a load gives the memory back
/// when the load ends, and a cancelled transcription is left behind.
/// Test: `ModelEngineTests`
@MainActor @Observable public final class ModelEngine: SpeechEngine {
    public private(set) var state: ModelState = .unknown

    private let store: ModelStore
    private let recognizer: any Recognizer
    /// False once the app released the model; a load that ends later gives its memory back.
    @ObservationIgnored private var isWanted = false
    /// Rolling transcriptions that run. They keep the model, also when the app releases it.
    @ObservationIgnored private var uses = 0
    @ObservationIgnored private var isRemoving = false
    @ObservationIgnored private var removals = 0
    @ObservationIgnored private var downloading: Task<Void, any Error>?
    @ObservationIgnored private var loading: Task<Void, any Error>?
    @ObservationIgnored private var unloading: Task<Void, Never>?
    /// Ends with the last transcription.
    @ObservationIgnored private var computing: Task<Void, Never>?
    /// Changes with each new state, so that a slow look does not overwrite a newer one.
    @ObservationIgnored private var changes = 0
    /// The number of the last download.
    @ObservationIgnored private var downloads = 0

    public init(store: ModelStore, recognizer: any Recognizer) {
        self.store = store
        self.recognizer = recognizer
    }

    private var isNeeded: Bool { !isRemoving && (isWanted || uses > 0) }
    private var bytes: Int64 { store.manifest.bytes }

    var minimumSamples: Int { recognizer.minimumSamples }

    private func show(_ next: ModelState) {
        changes += 1
        state = next
    }

    /// The error for the caller, after `state` says the same.
    private func report(_ error: any Error, _ step: ModelFailure.Step) -> any Error {
        switch error {
        case ModelProblem.damaged: show(.damaged(bytes: bytes))
        case ModelProblem.missing: show(.notDownloaded(bytes: bytes))
        default:
            let failure = ModelFailure(step, error)
            show(.failed(failure))
            return failure
        }
        return error
    }

    public func refresh() async {
        guard downloading == nil, loading == nil, state != .ready else { return }
        let before = changes
        let isInstalled = await store.isInstalled()
        guard changes == before else { return }
        show(isInstalled ? .downloaded : .notDownloaded(bytes: bytes))
    }

    // MARK: Files

    public func download() async throws {
        guard !isRemoving else { throw ModelProblem.missing }
        guard downloading == nil, loading == nil, state != .ready else { return }
        show(.downloading(0))
        downloads += 1
        let mine = downloads
        let progress: @Sendable (Double) -> Void = { fraction in
            Task { @MainActor in self.advance(to: fraction, of: mine) }
        }
        let task: Task<Void, any Error> = Task { [store] in
            guard await !store.isInstalled() else { return }
            try await store.download(progress)
        }
        downloading = task
        let result = await withTaskCancellationHandler { await task.result } onCancel: { task.cancel() }
        // `cancelDownload` was here, and perhaps a new download.
        guard downloading == task else { throw CancellationError() }
        downloading = nil
        do {
            try result.get()
            show(.downloaded)
        } catch where task.isCancelled {
            show(.notDownloaded(bytes: bytes))
            throw CancellationError()
        } catch {
            throw report(error, .download)
        }
    }

    /// Progress can arrive late: it never goes back, and it never follows the end.
    private func advance(to fraction: Double, of download: Int) {
        guard download == downloads, case .downloading(let old) = state,
              fraction >= old + 0.01 || (fraction == 1 && old < 1) else { return }
        show(.downloading(fraction))
    }

    public func cancelDownload() {
        guard let task = downloading else { return }
        task.cancel()
        downloading = nil
        show(.notDownloaded(bytes: bytes))
    }

    public func remove() async throws {
        isRemoving = true
        removals += 1
        defer { isRemoving = false }
        cancelDownload()
        release()
        _ = await loading?.result
        await unloading?.value
        do {
            try await store.remove()
        } catch {
            throw report(error, .remove)
        }
        show(.notDownloaded(bytes: bytes))
    }

    // MARK: Memory

    public func prepare() async throws {
        guard downloading == nil, !isRemoving else { throw ModelProblem.missing }
        isWanted = true
        try await loadIfNeeded()
    }

    private func loadIfNeeded() async throws {
        guard downloading == nil, !isRemoving else { throw ModelProblem.missing }
        while state != .ready {
            guard isNeeded else { throw CancellationError() }
            let task = loading ?? load()
            loading = task
            show(.preparing)
            let result = await task.result
            if loading == task { loading = nil }
            do {
                try result.get()
            } catch is CancellationError {
                // Released and wanted again while the old load gave its memory back: once more.
                if isNeeded { continue }
                throw CancellationError()
            } catch {
                throw report(error, .prepare)
            }
        }
    }

    private func load() -> Task<Void, any Error> {
        Task { [store, recognizer, unloading] in
            await unloading?.value
            try await recognizer.load(from: store.verified())
            guard isNeeded else {
                await recognizer.unload()
                throw CancellationError()
            }
            show(.ready)
        }
    }

    public func release() {
        isWanted = false
        giveBack()
    }

    /// Before the first pass of a rolling transcription. Loads nothing yet.
    func beginUse() { uses += 1 }

    /// The last one gives the memory back, unless the app wants the model.
    func endUse() {
        uses -= 1
        giveBack()
    }

    private func giveBack() {
        guard !isNeeded else { return }
        let isLoaded = state == .ready
        guard isLoaded || state == .preparing else { return }
        show(.downloaded)
        guard isLoaded else { return }
        unloading = Task { [recognizer, computing] in
            await computing?.value
            await recognizer.unload()
        }
    }

    // MARK: Sound

    public func transcribe(_ samples: [Float]) async throws -> String { try await recognition(of: samples).text }

    /// Like `transcribe`, with the doubts of the library.
    public func recognition(of samples: [Float]) async throws -> Recognition {
        guard state == .ready else { throw TranscriptionError.notReady }
        guard !samples.isEmpty else { return Recognition("") }
        return try await answer(for: samples) { [recognizer] in try await recognizer.recognition(of: $0) }
    }

    /// For a rolling transcription. The first call loads the model, and each one waits for its turn like `transcribe`. Both
    /// can take long, so `mayStart` is asked right before the model hears the sound. If not, it throws `Held`.
    func words(of samples: [Float],
               mayStart: @escaping @MainActor @Sendable () -> Bool) async throws -> [(text: String, start: Double, end: Double)] {
        guard let recognizer = recognizer as? any TimedRecognizer else { throw NoWordTimes() }
        let before = removals
        do {
            try await loadIfNeeded()
        } catch is CancellationError where removals != before {
            throw ModelProblem.missing
        }
        guard !samples.isEmpty else { return [] }
        return try await answer(for: samples) { sound in
            guard await mayStart() else { throw Held() }
            return try await recognizer.words(of: sound)
        }
    }

    /// The model hears one sound at a time, and each caller gets the answer to its own.
    private func answer<Answer: Sendable>(for samples: [Float],
                                          _ hear: @escaping @Sendable ([Float]) async throws -> Answer) async throws -> Answer {
        let missing = max(recognizer.minimumSamples - samples.count, 0)
        // A long recording is not copied.
        let sound = missing == 0 ? samples : samples + [Float](repeating: 0, count: missing)
        let work: Task<Answer, any Error> = Task.detached(priority: .userInitiated) { [computing] in
            await computing?.value
            try Task.checkCancellation()
            return try await hear(sound)
        }
        // The stream ends at once when the caller is cancelled; waiting for `work` itself would last to its end.
        let (answers, answer) = AsyncThrowingStream.makeStream(of: Answer.self)
        computing = Task {
            switch await work.result {
            case .success(let found):
                answer.yield(found)
                answer.finish()
            case .failure(let error):
                answer.finish(throwing: error)
            }
        }
        do {
            for try await found in answers { return found }
        } catch {
            throw TranscriptionError.failed(code: (error as NSError).code)
        }
        work.cancel()
        throw CancellationError()
    }
}
