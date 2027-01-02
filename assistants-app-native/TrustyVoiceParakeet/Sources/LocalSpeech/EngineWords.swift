import Foundation

/// The model of a `ModelEngine` gives no word times, so it cannot be used for a rolling transcription.
struct NoWordTimes: Error {}

/// The hold of a `RollingLoop`, for all who may start a pass.
@MainActor final class RollingHold {
    var isOn = false
}

/// A pass did not start, because a hold began while it waited.
struct Held: Error {}

/// Why: a second copy of the model would need its memory twice.
/// What: the one model of a `ModelEngine` for a rolling transcription. The engine loads it, keeps it and gives it back.
/// Test: `EngineWordsTests`
struct EngineWords: TimedRecognizer {
    let engine: ModelEngine
    let hold: RollingHold
    let minimumSamples: Int

    @MainActor init(_ engine: ModelEngine, _ hold: RollingHold) {
        self.engine = engine
        self.hold = hold
        minimumSamples = engine.minimumSamples
    }

    /// The files are the matter of the engine.
    func load(from folder: URL) async throws { throw ModelProblem.missing }
    func unload() async {}
    func text(of samples: [Float]) async throws -> String { try await engine.transcribe(samples) }
    func words(of samples: [Float]) async throws -> [(text: String, start: Double, end: Double)] {
        try await engine.words(of: samples) { [hold] in !hold.isOn }
    }
}
