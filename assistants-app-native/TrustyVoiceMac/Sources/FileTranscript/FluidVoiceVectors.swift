import CryptoKit
import FluidAudio
import Foundation

/// Why: the speaker step keeps no vectors, and its file is shared with the iPhone app, which compares no voices.
/// What: the numbers that the embedding model of the app gives for pieces of one track, and the mark of what made them.
/// The samples are read from the track, and nothing is written.
/// Test: the real model needs a Mac and real sound; `MeetingVoicesTests` use a fake.
public struct FluidVoiceVectors: Sendable {
    /// The pinned FluidAudio revision in Package.swift and the version of our way to cut and join. Change it with them.
    private static let way = "7e73ea3099706a21cf06e478c4440d1e9cdd0830/1"
    private let models = SpeakerModels()

    public init() { ModelHub.offlineMode = true }

    /// Nil when the list of model files cannot be read.
    public var mark: String? {
        guard let list = try? Data(contentsOf: models.checksums), !list.isEmpty else { return nil }
        return SHA256.hash(data: list).map { String(format: "%02x", $0) }.joined() + "/" + Self.way
    }

    /// One list of numbers for each piece.
    public func vectors(in file: URL, pieces: [ClosedRange<Double>]) async throws -> [[Float]] {
        let sound = try WaveSamples(file)
        let manager = OfflineDiarizerManager(config: FluidSpeakerSource.config)
        manager.initialize(models: try models.load())
        // The end of a turn can be after the last sample.
        let end = Double(sound.sampleCount) / Double(WaveFile.sampleRate)
        let spans = pieces.map { min($0.lowerBound, end)..<min($0.upperBound, end) }
        return try await manager.embedSpans(audioSource: sound, spans: spans)
    }
}
