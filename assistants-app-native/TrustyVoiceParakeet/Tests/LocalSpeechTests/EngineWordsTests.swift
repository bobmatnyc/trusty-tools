import Foundation
@testable import LocalSpeech
import LocalSpeechFakes
import Testing

/// A rolling transcription and the rest of the app share one model.
@MainActor struct EngineWordsTests {
    /// Kept for the whole test: its end deletes the files.
    private let files = TemporaryModel()
    private let recording: TestRecording
    private let model: ModelEngine
    private var engine: FakeTimedRecognizer { recording.engine }

    init() throws {
        recording = TestRecording(RollingLoopTests.script, seconds: 24, model: files.store)
        model = try #require(recording.model)
    }

    private func speakAndStop() async {
        recording.speak(to: 24)
        recording.loop.stop()
        await recording.ended()
    }

    @Test func theFirstPassLoadsTheModelAndTheEndGivesItBack() async throws {
        try await model.download()
        recording.start()
        #expect(engine.loads == 0 && model.state == .downloaded)
        await speakAndStop()
        #expect(recording.text == RollingLoopTests.all && recording.finals.count == 1)
        #expect(engine.loads == 1, "not again for each pass")
        #expect(model.state == .downloaded)
        await eventually { !engine.isLoaded }
        #expect(!engine.isLoaded)
    }

    @Test func aReleaseWaitsForTheEndOfTheRecording() async throws {
        try await model.download()
        try await model.prepare()
        recording.start()
        recording.speak(to: 3)
        await eventually { !engine.passes.isEmpty }
        model.release()
        #expect(model.state == .ready && engine.isLoaded)
        await speakAndStop()
        #expect(recording.text == RollingLoopTests.all)
        #expect(engine.loads == 1)
        await eventually { !engine.isLoaded }
        #expect(!engine.isLoaded && model.state == .downloaded)
    }

    @Test func aModelThatTheAppWantsStaysAfterTheRecording() async throws {
        try await model.download()
        try await model.prepare()
        recording.start()
        await speakAndStop()
        #expect(model.state == .ready && engine.isLoaded)
        model.release()
        await eventually { !engine.isLoaded }
        #expect(!engine.isLoaded)
    }

    @Test func aSecondRecordingKeepsTheModelOfTheFirst() async throws {
        try await model.download()
        recording.start()
        recording.speak(to: 3)
        await eventually { !engine.passes.isEmpty }
        recording.start()
        #expect(model.state == .ready)
        await speakAndStop()
        #expect(recording.text == RollingLoopTests.all && engine.loads == 1)
    }

    @Test func aDictationWaitsForItsTurnAndGetsItsOwnText() async throws {
        try await model.download()
        try await model.prepare()
        engine.hangs = true
        recording.start()
        recording.speak(to: 12, inOnePiece: true)
        await eventually { engine.hanging == 1 }
        let dictation = Task { try await model.transcribe(FakeTimedRecognizer.sound(seconds: 3)) }
        try await Task.sleep(for: .milliseconds(100))
        #expect(engine.passes.count == 1)
        engine.letGo()
        #expect(try await dictation.value == "the quick brown fox jumps")
        await speakAndStop()
        #expect(recording.text == RollingLoopTests.all)
        #expect(engine.mostAtOnce == 1)
    }

    // MARK: Hold: a pass that waits does not start any more

    private func rest() async { try? await Task.sleep(for: .milliseconds(200)) }

    @Test func aHoldDuringTheLoadStartsNoPass() async throws {
        try await model.download()
        engine.loadHangs = true
        recording.start()
        recording.speak(to: 12)
        await eventually { engine.loads == 1 }
        recording.loop.isHeld = true
        engine.letGo()
        await eventually { model.state == .ready }
        await rest()
        #expect(model.state == .ready && engine.passes.isEmpty)
        recording.loop.isHeld = false
        await speakAndStop()
        #expect(recording.text == RollingLoopTests.all && engine.loads == 1)
    }

    @Test func aHoldBehindADictationStartsNoPass() async throws {
        try await model.download()
        try await model.prepare()
        engine.hangs = true
        let dictation = Task { try await model.transcribe(FakeTimedRecognizer.sound(seconds: 3)) }
        await eventually { engine.hanging == 1 }
        recording.start()
        recording.speak(to: 12)
        // The pass waits behind the dictation now.
        await rest()
        recording.loop.isHeld = true
        engine.letGo()
        #expect(try await dictation.value == "the quick brown fox jumps")
        await rest()
        #expect(engine.passes.count == 1, "only the dictation")
        recording.loop.isHeld = false
        await speakAndStop()
        #expect(recording.text == RollingLoopTests.all && recording.finals.count == 1)
    }

    /// The memory of the model must not go away under a pass that computes.
    @Test func aCancelDuringAPassUnloadsTheModelAfterThePass() async throws {
        try await model.download()
        engine.hangs = true
        recording.start()
        recording.speak(to: 3)
        await eventually { engine.hanging == 1 }
        recording.loop.cancel()
        await recording.ended()
        await rest()
        #expect(engine.hanging == 1 && engine.isLoaded)
        engine.letGo()
        await eventually { !engine.isLoaded }
        #expect(!engine.isLoaded)
    }

    // MARK: Errors: none becomes a text or a final

    private func expectFailure(_ failure: TranscriptEvent.Failure) async {
        recording.start()
        await speakAndStop()
        #expect(recording.events == [.started(engine: "Fake", model: "Fake 1", language: "en"), .failed(failure)])
        #expect(engine.passes.isEmpty)
    }

    @Test func aMissingModelIsSaid() async {
        await expectFailure(.modelMissing)
        #expect(await files.host.urls.isEmpty, "nothing is downloaded by itself")
    }

    @Test func aDamagedModelIsSaid() async throws {
        try await model.download()
        try files.damageWeights()
        await expectFailure(.modelDamaged)
        #expect(engine.loads == 0)
    }

    @Test func aFailedLoadIsSaidOnce() async throws {
        try await model.download()
        engine.loadFails = true
        await expectFailure(.engine(code: (FakeFault() as NSError).code))
        #expect(engine.loads == 1, "a load can take minutes")
    }

    @Test func aModelWithoutWordTimesIsAnError() async throws {
        let plain = FakeRecognizer()
        let model = ModelEngine(store: files.store, recognizer: plain)
        try await model.download()
        let loop = RollingLoop(sharing: model, engine: "Fake", model: "Fake 1", language: "en", windowLimit: 15)
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        microphone.yield(FakeTimedRecognizer.sound(seconds: 5))
        microphone.finish()
        var last: TranscriptEvent?
        for await event in loop.start(audio) { last = event }
        #expect(last == .failed(.engine(code: (NoWordTimes() as NSError).code)))
        #expect(plain.loads == 0)
    }

    /// The user deletes the model while the recording runs.
    @Test func aRemovalEndsTheTranscription() async throws {
        try await model.download()
        recording.start()
        recording.speak(to: 3)
        await eventually { !engine.passes.isEmpty }
        try await model.remove()
        #expect(!engine.isLoaded && files.names.isEmpty)
        recording.speak(to: 24)
        await recording.ended()
        #expect(recording.events.last == .failed(.modelMissing) && recording.finals.isEmpty)
    }

    @Test func aRemovalDuringTheLoadIsAMissingModel() async throws {
        try await model.download()
        engine.loadHangs = true
        recording.start()
        recording.speak(to: 3)
        await eventually { engine.loads == 1 }
        let removal = Task { try await model.remove() }
        await eventually { model.state == .downloaded }
        engine.letGo()
        try await removal.value
        await recording.ended()
        #expect(recording.events.last == .failed(.modelMissing) && engine.passes.isEmpty)
    }
}
