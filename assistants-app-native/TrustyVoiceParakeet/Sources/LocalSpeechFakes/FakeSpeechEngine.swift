import LocalSpeech
import Observation

/// Why: the tests of an app must need no model, no network and no file.
/// What: a `SpeechEngine` that a test puts into any state. Each call ends at once, unless `hangs` is set.
/// Test: `FakeSpeechEngineTests`
@MainActor @Observable public final class FakeSpeechEngine: SpeechEngine {
    public var state: ModelState
    public var text: String
    /// The next `download`, `prepare`, `remove` or `transcribe` throws it, once.
    public var error: (any Error)?
    /// `download`, `prepare` and `transcribe` wait until `letGo`.
    public var hangs = false
    /// The sound of each `transcribe`, so that a test can look for its first sample.
    public private(set) var heard: [[Float]] = []
    public private(set) var refreshes = 0
    public private(set) var downloads = 0
    public private(set) var prepares = 0
    public private(set) var releases = 0
    public private(set) var removes = 0
    public static let bytes = ParakeetModel.current.bytes

    public init(state: ModelState = .ready, text: String = "fake words") {
        self.state = state
        self.text = text
    }

    public func letGo() { hangs = false }

    public func refresh() async {
        refreshes += 1
        if state == .unknown { state = .notDownloaded(bytes: Self.bytes) }
    }

    public func download() async throws {
        if case .downloading = state { return }
        downloads += 1
        let mine = downloads
        state = .downloading(0.5)
        do {
            while hangs, downloads == mine, case .downloading = state { try await pause() }
        } catch {
            if downloads == mine { cancelDownload() }
            throw error
        }
        guard downloads == mine, case .downloading = state else { throw CancellationError() }
        try end(.download)
        state = .downloaded
    }

    public func cancelDownload() {
        if case .downloading = state { state = .notDownloaded(bytes: Self.bytes) }
    }

    public func prepare() async throws {
        prepares += 1
        state = .preparing
        // Like the real one, it goes on when the task of the caller is cancelled.
        while hangs, state == .preparing {
            try? await pause()
            await Task.yield()
        }
        guard state == .preparing else { throw CancellationError() }
        try end(.prepare)
        state = .ready
    }

    public func release() {
        releases += 1
        if state == .ready || state == .preparing { state = .downloaded }
    }

    public func remove() async throws {
        removes += 1
        try end(.remove)
        state = .notDownloaded(bytes: Self.bytes)
    }

    public func transcribe(_ samples: [Float]) async throws -> String {
        guard state == .ready else { throw TranscriptionError.notReady }
        heard.append(samples)
        while hangs { try await pause() }
        if let error = takeError() { throw error }
        return samples.isEmpty ? "" : text
    }

    /// Ends with a `CancellationError` when the task of the caller is cancelled.
    private func pause() async throws { try await Task.sleep(for: .milliseconds(1)) }

    private func takeError() -> (any Error)? {
        defer { error = nil }
        return error
    }

    /// Throws the error of the test after `state` says the same.
    private func end(_ step: ModelFailure.Step) throws {
        guard let error = takeError() else { return }
        state = switch error {
        case ModelProblem.damaged: .damaged(bytes: Self.bytes)
        case ModelProblem.missing: .notDownloaded(bytes: Self.bytes)
        case let failure as ModelFailure: .failed(failure)
        default: .failed(ModelFailure(step: step, reason: .other, code: 1))
        }
        throw error
    }
}
