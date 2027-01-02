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

    /// Parakeet can give word times, so only the model is missing. It is not downloaded.
    @Test func textWhileTheUserSpeaksNeedsTheModel() async throws {
        let folder = FileManager.default.temporaryDirectory.appending(path: "ParakeetEngineTests-\(UUID().uuidString)")
        let engine = ModelEngine.parakeet(in: folder)
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        microphone.yield([Float](repeating: 0.1, count: 32_000))
        microphone.finish()
        var events: [TranscriptEvent] = []
        for await event in RollingLoop.parakeet(sharing: engine).start(audio) { events.append(event) }
        #expect(events == [.started(engine: "Parakeet", model: "Parakeet TDT 0.6B v2", language: "en"), .failed(.modelMissing)])
        #expect(engine.state == .notDownloaded(bytes: 464_413_247))
        #expect(!FileManager.default.fileExists(atPath: folder.path))
    }

    /// Trusty Voice for the Mac has the model at this place inside its folder for models. Another place would download it again.
    private static let place = "Parakeet/parakeet-tdt-0.6b-v2-coreml-ee09c569"

    @Test func aModelThatIsThereIsFound() async throws {
        let models = FileManager.default.temporaryDirectory.appending(path: "ParakeetEngineTests-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: models) }
        try FileManager.default.createDirectory(at: models.appending(path: Self.place), withIntermediateDirectories: true)
        let engine = ModelEngine.parakeet(in: models)
        await engine.refresh()
        #expect(engine.state == .downloaded)
    }

    /// The app may give a folder with other things in it.
    @Test func aRemovalLeavesTheOtherFoldersAlone() async throws {
        let models = FileManager.default.temporaryDirectory.appending(path: "ParakeetEngineTests-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: models) }
        for path in [Self.place, "Whisper"] {
            try FileManager.default.createDirectory(at: models.appending(path: path), withIntermediateDirectories: true)
        }
        try await ModelEngine.parakeet(in: models).remove()
        #expect(try FileManager.default.contentsOfDirectory(atPath: models.path) == ["Whisper"])
    }
}
