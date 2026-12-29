import Foundation
import LocalSpeech
import LocalSpeechFakes
import Testing
@testable import VoiceMacCore

@MainActor struct ModelTranscriberTests {
    let model = TemporaryModel(), recognizer = FakeRecognizer(), log = FakeLog()

    private func transcriber(_ pieces: [[Float]] = [[Float](repeating: 0.1, count: 16_000)], isComplete: Bool = true,
                             maximumSamples: Int = 1_000_000) async throws -> ModelTranscriber {
        try await model.store.download { _ in }
        return ModelTranscriber(store: model.store, recognizer: recognizer, log: log,
                                maximumSamples: maximumSamples) { _, take in
            for piece in pieces where !take(piece) { break }
            return isComplete
        }
    }

    @Test func itIsReadyOnlyAfterTheLoad() async throws {
        let engine = try await transcriber()
        #expect(await engine.model() == .needsPreparing)
        await #expect(throws: (any Error).self) { try await engine.begin(FakeSound(), broke: {}) }
        try await engine.prepare()
        #expect(await engine.model() == .ready)
        #expect(recognizer.loads == 1)
        try await engine.remove()
        #expect(!recognizer.isLoaded)
        #expect(await engine.model() == .needsDownload(bytes: 3_000_002))
    }

    @Test func aDamagedModelIsNeverLoaded() async throws {
        let engine = try await transcriber()
        try model.damageWeights()
        await #expect(throws: ModelProblem.damaged) { try await engine.prepare() }
        #expect(recognizer.loads == 0)
        #expect(await engine.model() == .needsDownload(bytes: 3_000_002))
    }

    @Test func aTextThatIsReadyAfterCancelIsNeverInserted() async throws {
        let store = FakeStore()
        store.engine = .parakeet
        let engine = try await transcriber()
        let rig = Rig(store: store, second: engine)
        await rig.app.settle()
        #expect(rig.app.model == .ready)
        await rig.record()
        recognizer.textHangs = true
        rig.keys.press(13, .option)
        await rig.wait { recognizer.isHanging }
        rig.app.cancel()
        #expect(rig.app.phase == .idle)
        // Core ML still computes; the cancel is complete and the next recording starts.
        await rig.app.settle()
        #expect(recognizer.isHanging)
        await rig.record()
        #expect(rig.app.phase == .recording)
        recognizer.release()
        try await Task.sleep(for: .milliseconds(100))
        #expect(rig.app.phase == .recording)
        #expect(rig.mac.presses == 0)
        #expect(rig.app.history.entries.isEmpty)
        recognizer.words = "new words"
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "new words")
        #expect(rig.mac.presses == 1)
    }

    /// The app was quit during a download, and Apple is chosen now.
    @Test func aStartDeletesTheRestsOfADownloadWithAppleToo() async throws {
        let engine = try await transcriber()
        for name in [".partial-old", "other"] {
            try FileManager.default.createDirectory(at: model.directory.appending(path: name), withIntermediateDirectories: true)
        }
        await model.host.setHangs(true)
        let download = Task { [model] in try await model.store.download { _ in } }
        await Rig().wait { model.names.count == 4 }
        let rig = Rig(second: engine)
        #expect(rig.app.engine == .apple)
        await rig.wait { !model.names.contains(".partial-old") }
        // The model, the other folder and the download that runs now stay.
        #expect(model.names.count == 3)
        #expect(model.names.contains("model-1") && model.names.contains("other"))
        #expect(!model.names.contains(".partial-old"))
        #expect(recognizer.loads == 0)
        download.cancel()
        _ = await download.result
    }

    @Test func aRecordingEndsAtTheLimitAndItsTextIsKept() async throws {
        let store = FakeStore()
        store.engine = .parakeet
        let engine = try await transcriber([[Float](repeating: 0.1, count: 4_000), [Float](repeating: 0.2, count: 4_000),
                                            [Float](repeating: 0.3, count: 4_000)], maximumSamples: 6_000)
        let rig = Rig(store: store, second: engine)
        await rig.app.settle()
        // Nobody presses Stop.
        rig.keys.press(13, .option)
        await rig.wait { rig.app.phase == .held("late words", .tooLong) }
        #expect(rig.app.phase == .held("late words", .tooLong))
        #expect(!rig.microphone.isOpen)
        #expect(rig.mac.presses == 0)
        #expect(rig.app.history.entries.map(\.text) == ["late words"])
        #expect(recognizer.heard == [[Float](repeating: 0.1, count: 4_000) + [Float](repeating: 0.2, count: 2_000)])
        #expect(Reason.tooLong.line.contains("60 minutes"))
    }

    @Test func aShortSoundIsFilledUpWithSilence() async throws {
        let engine = try await transcriber([[0.5, 0.5]])
        try await engine.prepare()
        try await engine.begin(FakeSound(), broke: {})
        #expect(await engine.finish() == Transcript(text: "late words", isComplete: true))
        #expect(recognizer.heard == [[0.5, 0.5] + [Float](repeating: 0, count: 4_798)])
    }

    @Test func wordsBeforeASoundErrorAreKept() async throws {
        let engine = try await transcriber([[0.5]], isComplete: false)
        try await engine.prepare()
        await confirmation { broke in
            try? await engine.begin(FakeSound(), broke: { broke() })
            #expect(await engine.finish() == Transcript(text: "late words", isComplete: false))
        }
    }

    @Test func aRecognitionErrorIsNotSilence() async throws {
        let engine = try await transcriber()
        try await engine.prepare()
        recognizer.fails = true
        try await engine.begin(FakeSound(), broke: {})
        #expect(await engine.finish() == Transcript(text: "", isComplete: false))
        #expect(log.events.count == 1)
    }

    @Test func onlyTheChosenEngineIsInMemory() async throws {
        let other = TemporaryModel(), otherRecognizer = FakeRecognizer()
        // Its end deletes the files.
        defer { withExtendedLifetime(other) {} }
        try await other.store.download { _ in }
        let rig = Rig(second: try await transcriber(),
                      third: ModelTranscriber(store: other.store, recognizer: otherRecognizer, log: log) { _, _ in true })
        for (engine, loaded) in [(EngineID.parakeet, [true, false]), (.whisper, [false, true]), (.parakeet, [true, false]),
                                 (.apple, [false, false])] {
            rig.app.chooseEngine(engine)
            await rig.app.settle()
            await rig.wait { [recognizer.isLoaded, otherRecognizer.isLoaded] == loaded }
            #expect([recognizer.isLoaded, otherRecognizer.isLoaded] == loaded)
        }
    }

    @Test func aModelWithoutTheLanguageOfTheMacIsNotOffered() async throws {
        let engine = ModelTranscriber(store: model.store, recognizer: recognizer, log: log, knowsLanguage: false) { _, _ in true }
        let rig = Rig(third: engine)
        rig.app.chooseEngine(.whisper)
        await rig.app.settle()
        #expect(rig.app.model?.offer(for: .whisper) == nil)
        await rig.record()
        #expect(rig.app.phase == .notice(.languageUnsupported))
        #expect(await model.host.urls.isEmpty)
    }

    @Test func aWrongListOfFilesIsSaidAndUsesNoOtherEngine() async throws {
        let source = try #require(URL(string: "https://huggingface.co/x/resolve/1/"))
        let wrong = ModelManifest(id: "model-1", source: source, files: [ModelFile("../other", 1, "")])
        let rig = Rig(third: ModelTranscriber.engine(with: wrong, in: model.directory, recognizer: recognizer, log: log,
                                                     knowsLanguage: true) { _, _ in true })
        rig.app.chooseEngine(.whisper)
        await rig.app.settle()
        let problem = EngineProblem(engine: .whisper, kind: .wrongFileList)
        #expect(rig.app.engineProblem == problem && rig.app.isPaneOpen)
        #expect(problem.line.contains("Whisper cannot run") && problem.line.contains("Choose another engine"))
        #expect(rig.app.model?.offer(for: .whisper) == nil && rig.app.removableBytes == nil)
        await rig.record()
        #expect(rig.app.phase == .notice(.notReady))
        #expect(rig.app.engineProblem == problem && rig.app.engine == .whisper)
        #expect(rig.microphone.starts == 0 && rig.transcriber.active == nil && recognizer.loads == 0)
        #expect(model.names.isEmpty)
    }

    @Test func leavingDuringTheLoadGivesTheMemoryBack() async throws {
        let engine = try await transcriber()
        recognizer.loadHangs = true
        let load = Task { try await engine.prepare() }
        await eventually { recognizer.isHanging }
        engine.unload()
        recognizer.release()
        await #expect(throws: CancellationError.self) { try await load.value }
        #expect(!recognizer.isLoaded)
        #expect(await engine.model() == .needsPreparing)
        try await engine.prepare()
        #expect(recognizer.isLoaded)
        #expect(await engine.model() == .ready)
    }
}
