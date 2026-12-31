import AVFAudio
import Foundation
import os
import Testing
@testable import TrustyVoiceKit

/// Makes no sound of its own. The test calls what the system would call.
private final class FakeSynthesizer: AVSpeechSynthesizer {
    private var utterance: AVSpeechUtterance?
    private var receive: ((AVAudioBuffer) -> Void)?
    let stops = OSAllocatedUnfairLock(initialState: 0)

    override func write(_ utterance: AVSpeechUtterance, toBufferCallback bufferCallback: @escaping AVSpeechSynthesizer.BufferCallback) {
        self.utterance = utterance
        receive = bufferCallback
    }
    /// The system can tell the delegate of the cancel at once, on the same thread.
    override func stopSpeaking(at boundary: AVSpeechBoundary) -> Bool {
        stops.withLock { $0 += 1 }
        didCancel()
        return true
    }

    /// Each buffer is 0.1 s long: 2,400 samples of the stream.
    func sound(_ buffers: Int = 1) {
        for _ in 0..<buffers { send(2_205) }
    }
    func send(_ frames: Int) { receive?(buffer(Array(repeating: 0.5, count: frames), rate: 22_050)) }
    func didFinish() {
        guard let utterance else { return }
        delegate?.speechSynthesizer?(self, didFinish: utterance)
    }
    func didCancel() {
        guard let utterance else { return }
        delegate?.speechSynthesizer?(self, didCancel: utterance)
    }
    func stream(_ clock: any DictationClock) -> AsyncThrowingStream<[Float], any Error> {
        SynthesisJob.stream(AVSpeechUtterance(string: "One."), with: self, sampleRate: 24_000, clock: clock)
    }
}

/// Speaks each text as 0.5 s of sound and then didFinish, never with an empty buffer. "lost" gives one frame only.
/// A stream that has not ended then times out at once.
private struct DelegateSpeech: SpeechSource {
    let sampleRate = 24_000.0
    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
        let voice = FakeSynthesizer(), clock = ManualClock()
        let stream = voice.stream(clock)
        if text.contains("lost") { voice.send(1) } else { voice.sound(5) }
        voice.didFinish()
        clock.advance(by: SynthesisWriter.patience)
        return stream
    }
}

/// The first sleep waits for `begin` and calls it after 4 s. No sleep takes real time.
private final class JumpingClock: DictationClock {
    private struct State {
        var now = Duration.zero
        var begin: (@Sendable () -> Void)?
        var hasSlept = false
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    var now: Duration { state.withLock { $0.now } }

    func begin(_ begin: @escaping @Sendable () -> Void) { state.withLock { $0.begin = begin } }

    func sleep(for duration: Duration) async throws {
        let isFirst = state.withLock { state in
            defer { state.hasSlept = true }
            return !state.hasSlept
        }
        guard isFirst else { return state.withLock { $0.now += duration } }
        while true {
            if let begin = state.withLock({ $0.begin }) {
                state.withLock { $0.now = .seconds(4) }
                begin()
                return state.withLock { $0.now = duration }
            }
            await Task.yield()
        }
    }
}

/// How the sound of the Apple voice ends. Where a test advances the clock, a stream that has not ended times out.
@Suite(.timeLimit(.minutes(2)))
struct AppleSpeechEndTests {
    private let clock = ManualClock()

    private func read(_ stream: AsyncThrowingStream<[Float], any Error>) async -> (count: Int, error: SpeechSourceError?) {
        var count = 0
        do {
            for try await samples in stream { count += samples.count }
            return (count, nil)
        } catch {
            if !(error is SpeechSourceError) { Issue.record(error) }
            return (count, error as? SpeechSourceError)
        }
    }
    private func readAfterTheTimeOut(_ stream: AsyncThrowingStream<[Float], any Error>) async -> (count: Int, error: SpeechSourceError?) {
        clock.advance(by: SynthesisWriter.patience)
        return await read(stream)
    }
    /// The converter may round its edges.
    private func isSound(_ count: Int, of buffers: Int) -> Bool { abs(count - buffers * 2_400) <= 32 }

    @Test func didFinishEndsTheStreamAfterAllSound() async {
        let voice = FakeSynthesizer(), stream = voice.stream(clock)
        voice.sound(10)
        voice.didFinish()
        let heard = await readAfterTheTimeOut(stream)
        #expect(heard.error == nil)
        #expect(isSound(heard.count, of: 10), "\(heard.count) samples")
        #expect(voice.stops.withLock { $0 } == 1)
    }

    @Test func bothSignsEndTheStreamOnce() async {
        for finishesFirst in [true, false] {
            let voice = FakeSynthesizer(), clock = ManualClock(), stream = voice.stream(clock)
            voice.sound(10)
            if finishesFirst { voice.didFinish() } else { voice.send(0) }
            clock.advance(by: SynthesisWriter.patience)
            let heard = await read(stream)
            if finishesFirst { voice.send(0) } else { voice.didFinish() }
            #expect(heard.error == nil, "didFinish first: \(finishesFirst)")
            #expect(isSound(heard.count, of: 10), "\(heard.count) samples, didFinish first: \(finishesFirst)")
            #expect(voice.stops.withLock { $0 } == 1)
        }
    }

    /// The last buffer, didFinish and nothing else at the same moment: the buffer is there whole or not at all.
    @Test func aBufferOnAnotherThreadIsNeverTorn() async {
        for _ in 0..<100 {
            let voice = FakeSynthesizer(), clock = ManualClock(), stream = voice.stream(clock)
            voice.sound(9)
            nonisolated(unsafe) let shared = voice
            DispatchQueue.concurrentPerform(iterations: 2) { $0 == 0 ? shared.sound() : shared.didFinish() }
            clock.advance(by: SynthesisWriter.patience)
            let heard = await read(stream)
            #expect(heard.error == nil)
            #expect(isSound(heard.count, of: 9) || isSound(heard.count, of: 10), "\(heard.count) samples")
        }
    }

    @Test func aCancelledVoiceIsNoNormalEnd() async {
        let voice = FakeSynthesizer(), stream = voice.stream(clock)
        voice.sound()
        voice.didCancel()
        voice.send(0)
        voice.didFinish()
        #expect(await readAfterTheTimeOut(stream).error == .timedOut)
    }

    /// Stopping calls the delegate inside the stop, so a lock that is held there would hang here. The system can also report
    /// the end after the stop. The synthesizer does not clear a freed delegate, so a late report must find it alive.
    @Test func aCancelledReaderStopsTheVoiceOnce() async {
        let voice = FakeSynthesizer(), stream = voice.stream(clock)
        let (began, signal) = AsyncStream.makeStream(of: Void.self)
        let reader = Task {
            for try await _ in stream { signal.finish() }
        }
        voice.sound(2)
        for await _ in began {}
        reader.cancel()
        _ = await reader.result
        voice.didFinish()
        voice.send(0)
        #expect(voice.stops.withLock { $0 } == 1)
    }

    /// The reply counts a part without a sample as `noAudio`.
    @Test func didFinishWithoutSoundGivesNoAudio() async {
        let voice = FakeSynthesizer(), stream = voice.stream(clock)
        voice.didFinish()
        let heard = await readAfterTheTimeOut(stream)
        #expect(heard.error == nil)
        #expect(heard.count == 0)
    }

    @Test func aBufferOfOneFrameIsNoSoundAndNoEnd() async {
        let lost = FakeSynthesizer(), empty = lost.stream(clock)
        lost.send(1)
        lost.didFinish()
        let nothing = await readAfterTheTimeOut(empty)
        #expect(nothing.error == nil)
        #expect(nothing.count == 0)

        let voice = FakeSynthesizer(), other = ManualClock(), stream = voice.stream(other)
        voice.send(1)
        voice.sound(10)
        voice.didFinish()
        other.advance(by: SynthesisWriter.patience)
        let heard = await read(stream)
        #expect(heard.error == nil)
        #expect(isSound(heard.count, of: 10), "\(heard.count) samples")
    }

    @Test func theTimeOutCountsFromTheLastBuffer() async {
        let clock = JumpingClock(), voice = FakeSynthesizer(), stream = voice.stream(clock)
        nonisolated(unsafe) let shared = voice
        clock.begin { shared.sound() }
        #expect(await read(stream).error == .timedOut)
        #expect(clock.now == .seconds(14), "the buffer came at 4 s")
    }

    // MARK: A whole reply

    /// What the conversation reports from the first sound to the end of the reply, and how many samples the player got.
    private func reply(_ text: String) async throws -> (events: [ConversationEvent], count: Int) {
        let audio = FakeVoiceAudio()
        let conversation = VoiceConversation(recognizer: FakeRecognizer(), speech: DelegateSpeech(), audio: audio, clock: clock)
        var events: [ConversationEvent] = []
        for await event in try await conversation.start() where event.microphone == nil {
            if event == .listening, events.isEmpty { try await conversation.speak(text) } else { events.append(event) }
            if case .replyEnded = event { break }
        }
        await conversation.stop()
        return (events, audio.played.reduce(0, +))
    }

    @Test func threeSentencesAreSpokenWholeWithoutANotice() async throws {
        let spoken = try await reply("One. Two! Three?")
        #expect(spoken.events == [.speaking, .replyEnded(.init(end: .finished, failedParts: 0))])
        #expect(abs(spoken.count - 3 * 12_000) <= 96, "\(spoken.count) samples")
    }

    @Test func aLostSentenceIsReportedAndTheOthersAreSpoken() async throws {
        let spoken = try await reply("One. This is lost. Three?")
        #expect(spoken.events == [.speaking, .replyPartFailed(.init(text: "This is lost.", reason: .noAudio)),
                                  .replyEnded(.init(end: .finished, failedParts: 1))])
        #expect(abs(spoken.count - 2 * 12_000) <= 64, "\(spoken.count) samples")
    }

    // MARK: The real voice

    /// The same call as in the app. It plays nothing. It fails, and says so, on a system without an English voice.
    @Test func theRealVoiceEndsSoonAfterItsSound() async throws {
        let locale = Locale(identifier: "en-US")
        let name = try #require(AppleVoice.inUse(for: locale)?.name, "NO APPLE VOICE HERE: the real voice was NOT tested")
        let source = AppleSpeechSource(locale: locale), time = ContinuousClock()
        for sentence in ["The first sentence is short.", "The second one follows it.", "And this is the third one."] {
            let start = time.now
            var last = start, count = 0
            for try await samples in source.audio(for: sentence) {
                count += samples.count
                last = time.now
            }
            let end = time.now, wait = last.duration(to: end)
            print("REAL VOICE \(name): \(Double(count) / source.sampleRate) s of sound, last one after \(start.duration(to: last)), end \(wait) later")
            try #require(count > 12_000, "half a second of sound at least")
            #expect(wait < .seconds(5), "the time-out is \(SynthesisWriter.patience)")
        }
    }

    /// A user who interrupts a reply does this. The voice can go on for a moment and report its end to nobody.
    /// A freed delegate would crash the whole test run here.
    @Test func theRealVoiceSurvivesAStopInTheMiddle() async throws {
        let locale = Locale(identifier: "en-US")
        _ = try #require(AppleVoice.inUse(for: locale), "NO APPLE VOICE HERE: the real voice was NOT tested")
        let source = AppleSpeechSource(locale: locale)
        let text = String(repeating: "This sentence is stopped in the middle. ", count: 20)
        for _ in 0..<10 {
            let (began, signal) = AsyncStream.makeStream(of: Void.self)
            let reader = Task {
                defer { signal.finish() }
                for try await _ in source.audio(for: text) { signal.finish() }
            }
            for await _ in began {}
            reader.cancel()
            _ = await reader.result
        }
        try await Task.sleep(for: .seconds(2))
        print("REAL VOICE stopped 10 times in the middle")
    }
}
