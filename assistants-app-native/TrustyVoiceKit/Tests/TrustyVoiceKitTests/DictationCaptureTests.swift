import Testing
@testable import TrustyVoiceKit

/// `CaptureAudio` without its permission question, which needs a device.
private struct GrantedCaptureAudio: DictationAudio {
    let adapter: CaptureAudio
    func requestAccess() async -> Bool { true }
    func start() async throws -> AsyncStream<DictationAudioEvent> { try await adapter.start() }
    func stop() async -> (any Error)? { await adapter.stop() }
}

/// Dictation through the real `StreamingCapture`, on a made-up microphone.
@Suite(.timeLimit(.minutes(1)))
struct DictationCaptureTests {
    private let source = FakeSource()
    private let recognizer = FakeRecognizer()
    private let refused = CaptureError.Cause(FakeSource.Refused())

    private func make() -> Dictation {
        let adapter = CaptureAudio(capture: StreamingCapture(source: source))
        return Dictation(recognizer: recognizer, audio: GrantedCaptureAudio(adapter: adapter), clock: ManualClock())
    }

    @Test func capturedSoundUpToTheStopReachesTheRecognizer() async throws {
        source.onStart = { $0.send(sound(1)) }
        source.onDrain = { source, done in
            source.send(sound(2))
            done(true)
        }
        recognizer.lastResult = "call the garage"
        let dictation = make()
        var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
        let started = await events.next()
        #expect(started == .listening)
        let outcome = await dictation.stop()
        #expect(outcome == DictationOutcome(text: "call the garage", error: nil, isComplete: true, releaseError: nil))
        #expect(recognizer.requests.first?.heard == [1, 2])
        #expect(source.stops == 1)
    }

    @Test func aStopReportsTheLostTailAndTheReleaseFailure() async throws {
        source.onStart = { $0.send(sound(1)) }
        source.onDrain = { $1(false) }
        source.onStop = { throw FakeSource.Refused() }
        recognizer.lastResult = "call"
        let dictation = make()
        var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
        let started = await events.next()
        #expect(started == .listening)
        let outcome = await dictation.stop()
        #expect(outcome == DictationOutcome(text: "call", error: nil, isComplete: false,
                                            releaseError: .capture(.sessionReleaseFailed(refused))))
    }

    @Test func aReleaseFailureAfterARecognizerErrorReachesTheCaller() async throws {
        source.onStart = { $0.send(sound(1)) }
        source.onStop = { throw FakeSource.Refused() }
        let dictation = make()
        var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
        let started = await events.next()
        #expect(started == .listening)
        recognizer.requests.last?.say("call the garage")
        recognizer.requests.last?.send(.failed(Refusal()))
        let words = await events.next()
        #expect(words == .text("call the garage"))
        let last = await events.next()
        #expect(last == .ended(DictationOutcome(text: "call the garage", error: .recognitionFailed(.init(Refusal())),
                                                isComplete: false,
                                                releaseError: .capture(.sessionReleaseFailed(refused)))))
        #expect(await dictation.stop() == nil)
        #expect(source.stops == 1)
    }

    @Test func aFailedCaptureStartReachesTheCaller() async throws {
        source.onStart = { _ in throw FakeSource.Refused() }
        source.onStop = { throw FakeSource.Refused() }
        let dictation = make()
        var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
        let last = await events.next()
        #expect(last == .ended(DictationOutcome(text: "", error: .capture(.startFailed(refused, sessionRelease: refused)),
                                                isComplete: false,
                                                releaseError: .capture(.sessionReleaseFailed(refused)))))
        #expect(await dictation.stop() == nil)
    }
}
