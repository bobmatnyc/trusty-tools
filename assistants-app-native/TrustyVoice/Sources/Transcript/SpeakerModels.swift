import CoreML
import CryptoKit
import FluidAudio
import Foundation

/// Why: only the models that came with the app may ever run. FluidAudio's own loader can download others, and it
/// ends the app when a model has another shape than it expects.
/// What: compares each file with the checksums that the build used, then loads the models directly with Core ML.
/// Test: `SpeakerModelsTests`
struct SpeakerModels: Sendable {
    var directory = Self.resources.appending(path: "SpeakerModels", directoryHint: .isDirectory)
    var checksums = Self.resources.appending(path: "SpeakerModels.sha256")

    #if os(macOS)
    /// The Mac app shares this file; its resources are not at the top of the bundle.
    private static let resources = Bundle.main.resourceURL ?? Bundle.main.bundleURL
    #else
    private static let resources = Bundle.main.bundleURL
    #endif

    /// Throws `TranscriptError.speakerModels` when a file is missing or differs.
    func verify() throws {
        guard let list = try? String(contentsOf: checksums, encoding: .utf8) else { throw TranscriptError.speakerModels }
        let lines = list.split(separator: "\n")
        guard !lines.isEmpty else { throw TranscriptError.speakerModels }
        for line in lines {
            try Task.checkCancellation()
            // As `shasum` writes it: the checksum, two spaces, the path.
            let parts = line.split(separator: " ", maxSplits: 1)
            guard parts.count == 2,
                  let data = try? Data(contentsOf: directory.appending(path: parts[1].trimmingCharacters(in: .whitespaces)),
                                       options: .mappedIfSafe),
                  SHA256.hash(data: data).map({ String(format: "%02x", $0) }).joined() == parts[0]
            else { throw TranscriptError.speakerModels }
        }
    }

    /// Not on the main actor: the first time, Core ML prepares the models for the device.
    func load() throws -> OfflineDiarizerModels {
        try verify()
        do {
            return OfflineDiarizerModels(
                segmentationModel: try model("Segmentation"),
                // FluidAudio runs this one on the CPU too; it is the fastest there.
                fbankModel: try model("FBank", on: .cpuOnly),
                embeddingModel: try model("Embedding"),
                pldaRhoModel: try model("PldaRho"),
                pldaPsi: try psi(),
                compilationDuration: 0)
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            throw TranscriptError.speakerModels
        }
    }

    private func model(_ name: String, on units: MLComputeUnits = Self.units) throws -> MLModel {
        try Task.checkCancellation()
        let configuration = MLModelConfiguration()
        configuration.computeUnits = units
        configuration.allowLowPrecisionAccumulationOnGPU = true
        return try MLModel(contentsOf: directory.appending(path: "\(name).mlmodelc", directoryHint: .isDirectory),
                           configuration: configuration)
    }

    #if targetEnvironment(simulator)
    /// The simulator has no Neural Engine.
    private static let units = MLComputeUnits.cpuOnly
    #else
    private static let units = MLComputeUnits.all
    #endif

    private struct Parameters: Decodable {
        struct Tensor: Decodable {
            let data: Data
            enum CodingKeys: String, CodingKey { case data = "data_base64" }
        }
        let tensors: [String: Tensor]
    }

    /// 32-bit floats. FluidAudio's reader for this file is private.
    private func psi() throws -> [Double] {
        let file = try Data(contentsOf: directory.appending(path: "plda-parameters.json"))
        guard let data = try JSONDecoder().decode(Parameters.self, from: file).tensors["psi"]?.data else {
            throw TranscriptError.speakerModels
        }
        return data.withUnsafeBytes { bytes in
            stride(from: 0, to: bytes.count - 3, by: 4).map { Double(bytes.loadUnaligned(fromByteOffset: $0, as: Float.self)) }
        }
    }
}
