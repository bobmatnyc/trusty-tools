import FluidAudio
import Foundation
import VoiceMacCore

/// Why: the user compares Parakeet with Apple's recognition.
/// What: loads the checked folder with FluidAudio's `loadLocal`, which has no download path, and switches
/// FluidAudio's downloads off as well. One silent second runs through the model before it counts as loaded,
/// so an error shows before the user speaks.
/// Test: scripts/remote-model-test.sh with the real model; `FakeRecognizer` stands in for it in tests.
public actor ParakeetRecognizer: Recognizer {
    enum Failure: Error { case notLoaded }

    public nonisolated let minimumSamples = ASRConstants.minimumRequiredSamples(forSampleRate: 16_000)
    private let version: AsrModelVersion
    private var manager: AsrManager?

    public init(_ model: ParakeetModel) {
        version = switch model {
        case .v2: .v2
        case .v3: .v3
        }
    }

    public func load(from folder: URL) async throws {
        ModelHub.offlineMode = true
        let manager = AsrManager(models: try AsrModels.loadLocal(from: folder, version: version))
        _ = try await text(of: [Float](repeating: 0, count: 16_000), with: manager)
        self.manager = manager
    }

    public func unload() async {
        let old = manager
        manager = nil
        await old?.cleanup()
    }

    public func text(of samples: [Float]) async throws -> String {
        guard let manager else { throw Failure.notLoaded }
        return try await text(of: samples, with: manager)
    }

    private func text(of samples: [Float], with manager: AsrManager) async throws -> String {
        var state = try TdtDecoderState(decoderLayers: version.decoderLayers)
        return try await manager.transcribe(samples, decoderState: &state).text
    }
}

extension ModelStore {
    /// Application Support, in a folder that backups leave out.
    public static func parakeet(in models: URL) -> ModelStore {
        ModelStore(ParakeetModel.current.manifest, in: models.appending(path: "Parakeet", directoryHint: .isDirectory),
                   host: HuggingFaceHost())
    }
}
