@testable import LocalSpeech
import LocalSpeechFakes
import Testing

@MainActor struct HoldTests {
    private let recording = TestRecording(RollingLoopTests.script, seconds: 24)
    private var engine: FakeTimedRecognizer { recording.engine }
    private var loop: RollingLoop { recording.loop }

    /// Long enough for a pass that must not start.
    private func rest() async { try? await Task.sleep(for: .milliseconds(200)) }

    @Test func aHoldKeepsTheSoundAndThenCatchesUp() async {
        loop.isHeld = true
        recording.start()
        recording.speak(to: 12)
        await rest()
        #expect(engine.passes.isEmpty)
        #expect(!recording.hasEnded)
        loop.isHeld = false
        await eventually { engine.passes.count == 1 }
        #expect(engine.passes.first??.upperBound == 12, "one pass for all sound of the hold")
        recording.speak(to: 24)
        loop.stop()
        await recording.ended()
        #expect(recording.text == RollingLoopTests.all && recording.finals.count == 1)
    }

    /// Without a model a recording fails at once, but not when the pass fell into a hold, also a short one.
    @Test(arguments: [false, true]) func aPassThatFailsInAHoldIsTriedAgain(isOverBefore: Bool) async {
        engine.hangs = true
        engine.error = ModelProblem.missing
        engine.fails = { [engine] _ in engine.passes.count == 1 }
        recording.start()
        recording.speak(to: 12, inOnePiece: true)
        await eventually { engine.hanging == 1 }
        loop.isHeld = true
        if isOverBefore { loop.isHeld = false }
        engine.letGo()
        await rest()
        #expect(!recording.hasEnded)
        #expect(engine.passes.count == (isOverBefore ? 2 : 1))
        loop.isHeld = false
        recording.speak(to: 24)
        loop.stop()
        await recording.ended()
        #expect(engine.passes[0] == engine.passes[1], "the same sound again")
        #expect(recording.text == RollingLoopTests.all && recording.finals.count == 1)
    }

    @Test func aStopInAHoldEndsAfterIt() async {
        loop.isHeld = true
        recording.start()
        recording.speak(to: 24)
        loop.stop()
        await rest()
        #expect(!recording.hasEnded && engine.passes.isEmpty)
        loop.isHeld = false
        await recording.ended()
        #expect(recording.text == RollingLoopTests.all && recording.finals.count == 1)
    }

    @Test func theFinalPassCanBeHeldToo() async {
        recording.start()
        recording.speak(to: 24, inOnePiece: true)
        await eventually { engine.passes.last??.upperBound == 24 }
        let passes = engine.passes.count
        loop.isHeld = true
        loop.stop()
        await rest()
        #expect(engine.passes.count == passes && !recording.hasEnded)
        loop.isHeld = false
        await recording.ended()
        #expect(recording.finals.count == 1)
    }

    @Test func aCancelInAHoldAnswersAtOnceAndTheHoldStays() async {
        loop.isHeld = true
        recording.start()
        recording.speak(to: 12)
        await rest()
        loop.cancel()
        await recording.ended()
        #expect(recording.events.last == .cancelled)
        recording.start()
        recording.speak(to: 24)
        loop.stop()
        await rest()
        #expect(engine.passes.isEmpty)
        loop.isHeld = false
        await recording.ended()
        #expect(recording.text == RollingLoopTests.all)
    }

    @Test func theFakeWaitsLikeTheRealOne() async {
        let fake = FakeRollingTranscriber()
        let stream = fake.start(AsyncStream { $0.finish() })
        fake.isHeld = true
        fake.stop()
        fake.stop()
        #expect(fake.isRunning && fake.stops == 1)
        fake.freeMemory()
        #expect(fake.memoryFrees == 1)
        fake.isHeld = false
        #expect(!fake.isRunning && fake.holds == [true, false])
        var last: TranscriptEvent?
        for await event in stream { last = event }
        #expect(last == .final([]))
    }
}
