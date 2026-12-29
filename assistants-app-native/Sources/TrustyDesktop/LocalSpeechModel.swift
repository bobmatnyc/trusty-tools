import LocalSpeech
import Observation

/// Why: the engine of the package reports errors and codes; the app needs one step at a time and sentences (#14631).
/// What: the `SpeechModel` of the app on the package's `SpeechEngine`. Each call starts one task and ends in
/// `engine.state`, which already says what an error means, so the errors themselves are not needed here. The app
/// never removes the files, so nothing can load them during a removal.
/// Test: `LocalSpeechModelTests` with the package's fake engine.
@MainActor @Observable final class LocalSpeechModel: SpeechModel {
    let name = "Parakeet"
    let about: String
    let downloadBytes: Int64
    private let engine: any SpeechEngine

    init(engine: any SpeechEngine, model: ParakeetModel = .current) {
        self.engine = engine
        downloadBytes = model.bytes
        about = "\(model.languages). Parakeet is by NVIDIA, converted by Fluid Inference, under CC BY 4.0. "
            + "The license texts are in the app bundle."
    }

    var state: SpeechModelState {
        switch engine.state {
        case .unknown: .unknown
        case .notDownloaded: .notDownloaded
        case .downloading(let part): .downloading(part)
        case .damaged: .damaged
        case .downloaded: .released
        case .preparing: .preparing
        case .ready: .ready
        case .failed(let failure): .failed(Self.sentence(failure), downloaded: failure.step == .prepare)
        }
    }

    /// Once, at the start: looks for the files, and loads them when they are here. Downloads nothing.
    func start() {
        Task {
            await engine.refresh()
            await load()
        }
    }

    func download() {
        Task {
            do { try await engine.download() } catch { return } // Failed or cancelled.
            await load()
        }
    }

    func cancelDownload() { engine.cancelDownload() }

    func prepare() { Task { await load() } }

    func release() { engine.release() }

    func transcribe(_ samples: [Float]) async throws -> String { try await engine.transcribe(samples) }

    /// Only with whole files that are not in memory, so it never meets a download.
    private func load() async {
        switch state {
        case .released, .failed(_, downloaded: true): try? await engine.prepare()
        default: break
        }
    }

    /// Follows "Parakeet does not work: ".
    static func sentence(_ failure: ModelFailure) -> String {
        switch (failure.reason, failure.step) {
        case (.noNetwork, _): "The download needs the internet. Check the connection and try again in Settings."
        case (.noSpace, _): "This Mac has not enough free space. Free some and try again in Settings."
        case (.other, .download): "The download failed (error \(failure.code)). Try again in Settings."
        case (.other, .prepare): "It could not be loaded (error \(failure.code)). Try again in Settings."
        case (.other, .remove): "Its files could not be deleted (error \(failure.code))."
        }
    }
}
