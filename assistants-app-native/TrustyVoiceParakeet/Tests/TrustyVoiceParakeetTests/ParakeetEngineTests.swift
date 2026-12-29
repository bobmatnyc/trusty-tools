import Foundation
import LocalSpeech
import Testing
import TrustyVoiceParakeet

/// The real engine without its model: nothing is loaded and nothing is downloaded.
@MainActor struct ParakeetEngineTests {
    @Test func itStartsNothing() async throws {
        let folder = FileManager.default.temporaryDirectory.appending(path: "ParakeetEngineTests-\(UUID().uuidString)")
        let engine = ModelEngine.parakeet(in: folder)
        #expect(engine.state == .unknown)
        await engine.refresh()
        #expect(engine.state == .notDownloaded(bytes: 464_413_247))
        #expect(!FileManager.default.fileExists(atPath: folder.path))
        #expect(ParakeetRecognizer(.current).minimumSamples > 0)
    }

    /// Trusty Voice for the Mac has the model in a folder with this name. Another name would download it again.
    @Test func aModelThatIsThereIsFound() async throws {
        let folder = FileManager.default.temporaryDirectory.appending(path: "ParakeetEngineTests-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: folder) }
        try FileManager.default.createDirectory(at: folder.appending(path: "parakeet-tdt-0.6b-v2-coreml-ee09c569"),
                                                withIntermediateDirectories: true)
        let engine = ModelEngine.parakeet(in: folder)
        await engine.refresh()
        #expect(engine.state == .downloaded)
    }
}
