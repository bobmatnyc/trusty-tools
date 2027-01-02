import Foundation
@testable import LocalSpeech
import LocalSpeechFakes
import Testing

/// The model needs much memory, and the recording of the app must survive in the background.
@MainActor struct HoldMemoryTests {
    /// Kept for the whole test: its end deletes the files.
    private let files = TemporaryModel()
    private let recording: TestRecording
    private let model: ModelEngine
    private var engine: FakeTimedRecognizer { recording.engine }
    private var loop: RollingLoop { recording.loop }

    init() throws {
        recording = TestRecording(RollingLoopTests.script, seconds: 24, model: files.store)
        model = try #require(recording.model)
    }

    private func rest() async { try? await Task.sleep(for: .milliseconds(200)) }

    /// The first sentence is confirmed, and the model is loaded.
    private func firstSentence() async throws {
        try await model.download()
        recording.start()
        for second in 1...9 {
            recording.speak(to: Double(second))
            await eventually { engine.passes.count >= second }
        }
        await eventually { !recording.confirmed.isEmpty }
    }

    private func speakAndStop() async {
        recording.speak(to: 24)
        loop.stop()
        await recording.ended()
    }

    @Test func aLongHoldUnloadsTheModelAndItsEndLoadsItAgain() async throws {
        try await firstSentence()
        loop.patience = .milliseconds(20)
        loop.isHeld = true
        await eventually { !engine.isLoaded }
        #expect(!engine.isLoaded && model.state == .downloaded)
        recording.speak(to: 20)
        await rest()
        #expect(engine.loads == 1 && !recording.hasEnded)
        loop.isHeld = false
        await speakAndStop()
        #expect(engine.loads == 2)
        #expect(recording.text == RollingLoopTests.all && recording.finals.count == 1)
        await eventually { !engine.isLoaded }
        #expect(!engine.isLoaded, "given back once for each time it was taken")
    }

    @Test func aShortHoldKeepsTheModel() async throws {
        try await firstSentence()
        loop.patience = .seconds(60)
        loop.isHeld = true
        let clock = try #require(loop.losingPatience)
        #expect(!clock.isCancelled)
        loop.isHeld = false
        #expect(clock.isCancelled, "or it takes the model away after the hold")
        #expect(engine.isLoaded && engine.loads == 1)
        await speakAndStop()
        #expect(engine.loads == 1 && recording.text == RollingLoopTests.all)
    }

    @Test func shortMemoryUnloadsAtOnceButOnlyInAHold() async throws {
        try await firstSentence()
        loop.patience = .seconds(60)
        loop.freeMemory()
        #expect(model.state == .ready)
        loop.isHeld = true
        #expect(model.state == .ready)
        loop.freeMemory()
        loop.freeMemory()
        #expect(model.state == .downloaded)
        await eventually { !engine.isLoaded }
        #expect(!engine.isLoaded)
        loop.isHeld = false
        await speakAndStop()
        #expect(engine.loads == 2 && recording.text == RollingLoopTests.all)
    }

    @Test func aHoldLeavesAModelThatTheAppWants() async throws {
        try await model.download()
        try await model.prepare()
        recording.start()
        loop.isHeld = true
        loop.freeMemory()
        #expect(model.state == .ready)
        model.release()
        #expect(model.state == .downloaded)
        loop.cancel()
    }

    @Test func aPassThatRunsKeepsTheModelToItsEnd() async throws {
        try await model.download()
        engine.hangs = true
        recording.start()
        recording.speak(to: 12, inOnePiece: true)
        await eventually { engine.hanging == 1 }
        loop.isHeld = true
        loop.freeMemory()
        await rest()
        #expect(engine.isLoaded)
        engine.letGo()
        await eventually { !engine.isLoaded }
        #expect(!engine.isLoaded)
        loop.isHeld = false
        await speakAndStop()
        #expect(recording.text == RollingLoopTests.all)
    }

    @Test func aFailedLoadAfterAHoldEndsOnlyTheText() async throws {
        try await firstSentence()
        loop.isHeld = true
        loop.freeMemory()
        engine.loadFails = true
        loop.isHeld = false
        await speakAndStop()
        #expect(recording.events.last == .failed(.engine(code: (FakeFault() as NSError).code)))
        #expect(recording.text == RollingLoopTests.sentence && recording.finals.isEmpty)
        #expect(engine.loads == 2)
    }

    /// The hold is for the whole app, so it can be older than the recording.
    @Test func aRecordingThatStartsInAHoldGivesTheModelBackToo() async throws {
        try await firstSentence()
        loop.patience = .milliseconds(100)
        loop.isHeld = true
        recording.start()
        #expect(model.state == .ready)
        await eventually { !engine.isLoaded }
        #expect(!engine.isLoaded)
        loop.isHeld = false
        await speakAndStop()
        #expect(recording.text == RollingLoopTests.all)
    }
}
