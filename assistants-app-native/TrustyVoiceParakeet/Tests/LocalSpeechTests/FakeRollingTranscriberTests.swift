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
        #expect(await all(stream) == [
            Self.started, .update(confirmed: [], provisional: "on"),
            .update(confirmed: [Segment(id: 1, start: 0, end: 1, text: "one")], provisional: "tw"),
            .update(confirmed: [Segment(id: 2, start: 2, end: 3, text: "two"), Segment(id: 3, start: 4, end: 5, text: "three"),
                                Segment(id: 4, start: 6, end: 7, text: "four")], provisional: ""),
            .final([FinalGroup(liveIDs: [1], start: 0, end: 1, text: ""), FinalGroup(liveIDs: [2, 3], start: 2, end: 5, text: "better"),
                    FinalGroup(liveIDs: [4], start: 6, end: 7, text: "")])
        ])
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
}
