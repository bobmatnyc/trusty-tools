import Foundation
@testable import LocalSpeech
import LocalSpeechFakes
import Testing

/// One recording with the fake engine, and all its events.
@MainActor final class TestRecording {
    let engine: FakeTimedRecognizer
    let loop: RollingLoop
    /// Only with a model in files.
    let model: ModelEngine?
    private(set) var events: [TranscriptEvent] = []
    private(set) var hasEnded = false
    private let sound: [Float]
    private var spoken = 0
    /// The number of the last `start`: a reader of an old one must not write any more.
    private var starts = 0
    private var microphone: AsyncStream<[Float]>.Continuation?
    /// Kept, as an app can do: a stream that nobody has any more could end by itself.
    private var audio: AsyncStream<[Float]>?
    /// `onTermination` of the microphone came, and it takes no more sound.
    private(set) var isMicrophoneOver = false

    init(_ script: [FakeTimedRecognizer.Word], seconds: Double, silence: [Range<Double>] = [],
         makeSound: @escaping () throws -> RollingSound = { try RollingSound() }) {
        engine = FakeTimedRecognizer(script)
        model = nil
        loop = RollingLoop(recognizer: engine, engine: "Fake", model: "Fake 1", language: "en", windowLimit: 15, makeSound: makeSound)
        sound = FakeTimedRecognizer.sound(seconds: seconds, silence: silence)
    }

    /// With the engine that an app has for its model.
    init(_ script: [FakeTimedRecognizer.Word], seconds: Double, model store: ModelStore) {
        engine = FakeTimedRecognizer(script)
        let model = ModelEngine(store: store, recognizer: engine)
        self.model = model
        loop = RollingLoop(sharing: model, engine: "Fake", model: "Fake 1", language: "en", windowLimit: 15)
        sound = FakeTimedRecognizer.sound(seconds: seconds)
    }

    /// The events go here, until the next `start`.
    func start() {
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        self.microphone = microphone
        self.audio = audio
        (events, hasEnded, spoken, isMicrophoneOver) = ([], false, 0, false)
        starts += 1
        let mine = starts
        microphone.onTermination = { [weak self] _ in Task { @MainActor [weak self] in self?.microphoneEnded(mine) } }
        let stream = loop.start(audio)
        Task {
            for await event in stream where starts == mine { events.append(event) }
            if starts == mine { hasEnded = true }
        }
    }

    private func microphoneEnded(_ start: Int) {
        guard start == starts, let microphone, case .terminated = microphone.yield([0]) else { return }
        isMicrophoneOver = true
    }

    /// In pieces of a tenth of a second, as a microphone does.
    func speak(to seconds: Double, inOnePiece: Bool = false) {
        let end = min(Int(seconds * 16_000), sound.count)
        while spoken < end {
            let next = inOnePiece ? end : min(spoken + 1_600, end)
            microphone?.yield(Array(sound[spoken..<next]))
            spoken = next
        }
    }

    func endOfSound() { microphone?.finish() }
    func ended() async { await eventually { self.hasEnded } }

    var confirmed: [Segment] {
        events.flatMap { event -> [Segment] in if case .update(let confirmed, _) = event { confirmed } else { [] } }
    }
    var provisional: String? {
        events.compactMap { event -> String? in if case .update(_, let provisional) = event { provisional } else { nil } }.last
    }
    var text: String { confirmed.map(\.text).joined(separator: " ") }
    var finals: [[FinalGroup]] {
        events.compactMap { event -> [FinalGroup]? in if case .final(let groups) = event { groups } else { nil } }
    }
}

/// An error of the engine, and what the app gets.
struct EngineFault: Sendable {
    let error: any Error
    let failure: TranscriptEvent.Failure

    static let all = [
        EngineFault(error: ModelProblem.missing, failure: .modelMissing),
        EngineFault(error: TranscriptionError.notReady, failure: .modelMissing),
        EngineFault(error: ModelProblem.damaged, failure: .modelDamaged),
        EngineFault(error: TranscriptionError.failed(code: 7), failure: .engine(code: 7))
    ]
}

@MainActor struct RollingLoopTests {
    static let sentence = "the quick brown fox jumps over the lazy dog and then it sleeps"
    /// The same sentence at 1, 9 and 17 seconds, silence between them.
    static let script = [1.0, 9, 17].flatMap { FakeTimedRecognizer.words(sentence, from: $0) }
    static let all = script.map(\.text).joined(separator: " ")

    private func expectOrder(_ segments: [Segment]) {
        #expect(zip(segments, segments.dropFirst()).allSatisfy { $0.id < $1.id && $0.end <= $1.start })
        #expect(segments.allSatisfy { $0.start <= $0.end && !$0.text.isEmpty })
    }

    @Test func theTextGrowsWhileTheUserSpeaks() async {
        let recording = TestRecording(Self.script, seconds: 24)
        recording.start()
        for second in 1...9 {
            recording.speak(to: Double(second))
            await eventually { recording.engine.passes.count >= second }
        }
        await eventually { !recording.confirmed.isEmpty }
        #expect(recording.events.first == .started(engine: "Fake", model: "Fake 1", language: "en"))
        #expect(recording.text == Self.sentence, "confirmed before Stop")
        #expect(recording.finals.isEmpty)
        recording.speak(to: 11)
        await eventually { recording.provisional?.hasPrefix("the quick") == true }
        #expect(recording.provisional?.hasPrefix("the quick") == true)
        recording.speak(to: 24)
        recording.loop.stop()
        await recording.ended()
        #expect(recording.text == Self.all)
        #expect(recording.provisional == "")
        expectOrder(recording.confirmed)
        #expect(recording.finals.count == 1)
        guard case .final(let groups)? = recording.events.last else { Issue.record("no final at the end"); return }
        #expect(groups.flatMap(\.liveIDs) == recording.confirmed.map(\.id))
        #expect(recording.engine.mostAtOnce == 1)
    }

    /// Words from the first to the last tenth of a second, without a pause.
    @Test func aStopLosesNoWordAtTheEdges() async {
        let script = FakeTimedRecognizer.words((0..<120).map { "w\($0)" }.joined(separator: " "), length: 0.35, pause: 0.05)
        let recording = TestRecording(script, seconds: 48)
        recording.start()
        recording.speak(to: 48)
        recording.loop.stop()
        await recording.ended()
        #expect(recording.text == script.map(\.text).joined(separator: " "))
        expectOrder(recording.confirmed)
    }

    @Test func theEndOfTheSoundIsAStop() async {
        let recording = TestRecording(Self.script, seconds: 24)
        recording.start()
        recording.speak(to: 24)
        recording.endOfSound()
        await recording.ended()
        #expect(recording.text == Self.all && recording.finals.count == 1)
    }

    /// Ten seconds of sound come during one pass: one more pass takes them all.
    @Test func aSlowEngineGetsFewerPassesAndNoQueue() async {
        let recording = TestRecording(Self.script, seconds: 24)
        recording.engine.hangs = true
        recording.start()
        recording.speak(to: 2)
        await eventually { recording.engine.hanging == 1 }
        recording.speak(to: 12)
        try? await Task.sleep(for: .milliseconds(200))
        #expect(recording.engine.passes.count == 1)
        recording.engine.letGo()
        await eventually { recording.engine.passes.count == 2 }
        #expect(recording.engine.passes.last??.upperBound == 12)
        #expect(recording.engine.mostAtOnce == 1)
        recording.loop.cancel()
    }

    @Test func aPassNeverGetsMoreThanItsWindow() async {
        let recording = TestRecording(Self.script, seconds: 100)
        recording.start()
        recording.speak(to: 100)
        recording.loop.stop()
        await recording.ended()
        #expect(recording.engine.lengths.allSatisfy { $0 <= 15 * 16_000 })
        #expect(recording.text == Self.all)
    }

    @Test func silenceGivesNoWords() async {
        let recording = TestRecording(Self.script, seconds: 20, silence: [0..<20])
        recording.engine.change = { _, _ in [("Thank", 0, 1), ("you.", 1, 2)] }
        recording.start()
        recording.speak(to: 20)
        recording.loop.stop()
        await recording.ended()
        #expect(recording.engine.passes.isEmpty)
        #expect(recording.events == [.started(engine: "Fake", model: "Fake 1", language: "en"), .final([])])
    }

    @Test func noSoundAtAllIsAnEmptyFinal() async {
        let recording = TestRecording([], seconds: 1)
        recording.start()
        recording.loop.stop()
        await recording.ended()
        #expect(recording.finals == [[]])
    }

    // MARK: Stop, cancel, start

    @Test func aStopDuringAPassUsesThePassAndTheRest() async {
        let recording = TestRecording(Self.script, seconds: 24)
        recording.engine.hangs = true
        recording.start()
        recording.speak(to: 3)
        await eventually { recording.engine.hanging == 1 }
        recording.speak(to: 24)
        recording.loop.stop()
        recording.loop.stop()
        #expect(!recording.hasEnded)
        recording.engine.letGo()
        await recording.ended()
        #expect(recording.text == Self.all && recording.finals.count == 1)
    }

    @Test func aCancelDuringAPassAnswersAtOnce() async {
        let recording = TestRecording(Self.script, seconds: 24)
        recording.engine.hangs = true
        recording.start()
        recording.speak(to: 3)
        await eventually { recording.engine.hanging == 1 }
        recording.loop.cancel()
        recording.loop.cancel()
        recording.loop.stop()
        await recording.ended()
        #expect(recording.engine.hanging == 1, "the engine still computes")
        #expect(recording.events == [.started(engine: "Fake", model: "Fake 1", language: "en"), .cancelled])
        recording.engine.letGo()
    }

    @Test func aSecondStartCancelsTheFirstAndWaitsForItsPass() async {
        let first = TestRecording(Self.script, seconds: 24)
        first.engine.hangs = true
        first.start()
        first.speak(to: 3)
        await eventually { first.engine.hanging == 1 }
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        microphone.yield(FakeTimedRecognizer.sound(seconds: 8))
        microphone.finish()
        let stream = first.loop.start(audio)
        await first.ended()
        #expect(first.events.last == .cancelled)
        #expect(first.engine.passes.count == 1)
        first.engine.letGo()
        var text = "", last: TranscriptEvent?
        for await event in stream {
            if case .update(let confirmed, _) = event { text += confirmed.map(\.text).joined(separator: " ") }
            last = event
        }
        #expect(text == Self.sentence)
        guard case .final? = last else { Issue.record("no final"); return }
        #expect(first.engine.mostAtOnce == 1)
    }

    @Test func aCancelBeforeTheFirstSoundIsOnlyACancel() async {
        let recording = TestRecording(Self.script, seconds: 24)
        recording.start()
        recording.loop.cancel()
        recording.speak(to: 24)
        await recording.ended()
        #expect(recording.events == [.started(engine: "Fake", model: "Fake 1", language: "en"), .cancelled])
        #expect(recording.engine.passes.isEmpty)
    }

    /// Right after Stop, and while the final pass runs.
    @Test(arguments: [false, true]) func aStartAfterStopCancelsTheOldRecording(isInFinalPass: Bool) async {
        let first = TestRecording(Self.script, seconds: 24)
        first.start()
        first.speak(to: 24, inOnePiece: true)
        if isInFinalPass {
            // The live part has heard everything, so the next pass is the final one.
            await eventually { first.engine.passes.last??.upperBound == 24 }
            first.engine.hangs = true
        }
        first.loop.stop()
        if isInFinalPass {
            await eventually { first.engine.hanging == 1 }
            #expect(first.engine.passes.last??.lowerBound == 0)
        }
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        microphone.yield(FakeTimedRecognizer.sound(seconds: 8))
        microphone.finish()
        let stream = first.loop.start(audio)
        await first.ended()
        #expect(first.events.last == .cancelled && first.finals.isEmpty)
        first.engine.letGo()
        var text = "", last: TranscriptEvent?
        for await event in stream {
            if case .update(let confirmed, _) = event { text += confirmed.map(\.text).joined(separator: " ") }
            last = event
        }
        #expect(text == Self.sentence)
        guard case .final? = last else { Issue.record("no final"); return }
        #expect(first.engine.mostAtOnce == 1)
    }

    @Test func nobodyWhoReadsDuringAPassIsACancelToo() async {
        let recording = TestRecording(Self.script, seconds: 24)
        recording.engine.hangs = true
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        let (ends, end) = AsyncStream.makeStream(of: Void.self)
        microphone.onTermination = { _ in end.finish() }
        let stream = recording.loop.start(audio)
        let reader = Task { for await _ in stream {} }
        microphone.yield(FakeTimedRecognizer.sound(seconds: 24))
        await eventually { recording.engine.hanging == 1 }
        reader.cancel()
        await reader.value
        for await _ in ends {}
        recording.engine.letGo()
        await eventually { recording.engine.hanging == 0 }
        try? await Task.sleep(for: .milliseconds(200))
        #expect(recording.engine.passes.count == 1, "no pass follows")
    }

    @Test func nobodyWhoReadsIsACancel() async {
        let recording = TestRecording(Self.script, seconds: 24)
        let (audio, microphone) = AsyncStream.makeStream(of: [Float].self)
        let (ends, end) = AsyncStream.makeStream(of: Void.self)
        microphone.onTermination = { _ in end.finish() }
        let stream = recording.loop.start(audio)
        let reader = Task { for await _ in stream {} }
        reader.cancel()
        await reader.value
        for await _ in ends {}
        microphone.yield(FakeTimedRecognizer.sound(seconds: 3))
        try? await Task.sleep(for: .milliseconds(50))
        #expect(recording.engine.passes.isEmpty)
    }

    // MARK: Errors

    @Test(arguments: EngineFault.all) func aFailureEndsWithoutFinalAndKeepsTheConfirmed(fault: EngineFault) async {
        let recording = TestRecording(Self.script, seconds: 24)
        recording.start()
        for second in 1...9 {
            recording.speak(to: Double(second))
            await eventually { recording.engine.passes.count >= second }
        }
        await eventually { !recording.confirmed.isEmpty }
        recording.engine.error = fault.error
        recording.speak(to: 24)
        await recording.ended()
        #expect(recording.text == Self.sentence)
        #expect(recording.events.last == .failed(fault.failure))
        #expect(recording.finals.isEmpty)
        recording.engine.error = nil
        recording.start()
        recording.speak(to: 24)
        recording.loop.stop()
        await recording.ended()
        #expect(recording.text == Self.all, "the next recording works")
    }
}
