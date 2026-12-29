import LocalSpeech
import LocalSpeechFakes
import Testing

/// The fake must keep the rules of the real one, or the tests of a screen prove nothing.
@MainActor struct FakeRollingTranscriberTests {
    private let fake = FakeRollingTranscriber()
    private static let started = TranscriptEvent.started(engine: "Fake", model: "Fake 1", language: "en")

    private func start() -> AsyncStream<TranscriptEvent> { fake.start(AsyncStream { $0.finish() }) }

    private func all(_ stream: AsyncStream<TranscriptEvent>) async -> [TranscriptEvent] {
        var events: [TranscriptEvent] = []
        for await event in stream { events.append(event) }
        return events
    }

    @Test func aStopGivesTheGroupsAndEnds() async {
        fake.replacements = [(ids: [2, 3], text: "better")]
        let stream = start()
        fake.show(provisional: "on")
        fake.confirm("one", provisional: "tw")
        fake.confirm("two", "three", "four")
        fake.stop()
        fake.confirm("late")
        fake.stop()
        let expected: [TranscriptEvent] = [
            Self.started, .update(confirmed: [], provisional: "on"),
            .update(confirmed: [Segment(id: 1, start: 0, end: 1, text: "one")], provisional: "tw"),
            .update(confirmed: [Segment(id: 2, start: 2, end: 3, text: "two"), Segment(id: 3, start: 4, end: 5, text: "three"),
                                Segment(id: 4, start: 6, end: 7, text: "four")], provisional: ""),
            .final([FinalGroup(liveIDs: [1], start: 0, end: 1, text: ""), FinalGroup(liveIDs: [2, 3], start: 2, end: 5, text: "better"),
                    FinalGroup(liveIDs: [4], start: 6, end: 7, text: "")])
        ]
        let events = await all(stream)
        #expect(events == expected)
        #expect(fake.stops == 1 && fake.confirmed.count == 4)
    }

    @Test func aFailureAndACancelGiveNoFinal() async {
        var stream = start()
        fake.confirm("one")
        fake.fail(.modelDamaged)
        #expect(await all(stream).last == .failed(.modelDamaged))
        stream = start()
        fake.holdsFinal = true
        fake.stop()
        #expect(fake.isRunning)
        fake.cancel()
        fake.finish()
        #expect(await all(stream) == [Self.started, .cancelled])
        #expect(fake.confirmed.isEmpty)
    }

    @Test func aSecondStartCancelsTheFirst() async {
        let first = start(), second = start()
        fake.stop()
        #expect(await all(first) == [Self.started, .cancelled])
        #expect(await all(second) == [Self.started, .final([])])
        #expect(fake.starts == 2)
    }

    @Test func theEndOfTheSoundIsAStop() async throws {
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        let stream = fake.start(audio)
        fake.confirm("one")
        microphone.yield([0.5])
        var heard: [Float] = []
        for await samples in try #require(fake.audio) {
            heard = samples
            break
        }
        #expect(heard == [0.5])
        #expect(fake.isRunning)
        microphone.finish()
        await eventually { !fake.isRunning }
        #expect(!fake.isRunning && fake.stops == 0)
        fake.fail(.modelMissing)
        guard case .final? = await all(stream).last else { Issue.record("no final after the end of the sound"); return }
    }

    @Test func aCancelledReaderIsACancel() async {
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        let stream = fake.start(audio)
        let reader = Task { for await _ in stream {} }
        reader.cancel()
        await eventually { !fake.isRunning }
        #expect(!fake.isRunning && fake.cancels == 0)
        #expect(await takesNoMore(microphone))
        withExtendedLifetime(audio) {}
    }

    /// The last pass of the real one can take minutes.
    @Test func aStopEndsTheSoundBeforeTheFinal() async {
        fake.holdsFinal = true
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        let stream = fake.start(audio)
        fake.stop()
        #expect(await takesNoMore(microphone))
        #expect(fake.isRunning)
        fake.finish()
        guard case .final? = await all(stream).last else { Issue.record("no final"); return }
        withExtendedLifetime(audio) {}
    }

    /// Else an app would collect sound with the real one and not see it in its tests.
    @Test(arguments: ["stop", "cancel", "fail"]) func eachEndEndsTheSoundOfTheApp(end: String) async {
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        let stream = fake.start(audio)
        switch end {
        case "stop": fake.stop()
        case "cancel": fake.cancel()
        default: fake.fail(.modelMissing)
        }
        #expect(await takesNoMore(microphone))
        withExtendedLifetime((audio, stream)) {}
    }

    private func takesNoMore(_ microphone: AsyncStream<[Float]>.Continuation) async -> Bool {
        var isOver = false
        await eventually {
            if case .terminated = microphone.yield([0]) { isOver = true }
            return isOver
        }
        return isOver
    }
}
