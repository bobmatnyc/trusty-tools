import Foundation
import Testing
@testable import TrustyVoiceKit

@Suite(.timeLimit(.minutes(1)))
struct DictationTests {
    let recognizer = FakeRecognizer()
    let audio = FakeAudio()
    let clock = ManualClock()

    private func make() -> Dictation { Dictation(recognizer: recognizer, audio: audio, clock: clock) }

    private func collect(_ stream: AsyncStream<DictationEvent>) async -> [DictationEvent] {
        var events: [DictationEvent] = []
        for await event in stream.withoutMicrophone { events.append(event) }
        return events
    }

    /// Starts `dictation` and keeps it alive until its stream has finished.
    private func events(of dictation: Dictation) async throws -> [DictationEvent] {
        let events = await collect(try await dictation.start())
        #expect(await dictation.stop() == nil)
        return events
    }

    private func ended(_ text: String, _ error: DictationError? = nil, complete: Bool = false,
                       release: DictationError? = nil) -> DictationOutcome {
        DictationOutcome(text: text, error: error, isComplete: complete, releaseError: release)
    }

    @Test func nothingHappensBeforeTheStart() async {
        let dictation = make()
        #expect(await dictation.stop() == nil)
        #expect(audio.asked == 0)
        #expect(audio.starts == 0)
        #expect(recognizer.asked == 0)
        #expect(recognizer.requests.isEmpty)
    }

    @Test func deliversTextAndTheOutcome() async throws {
        recognizer.lastResult = "Call the garage."
        let dictation = make()
        var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
        let started = await events.next()
        #expect(started == .listening)
        recognizer.requests.last?.say("call the")
        let event2 = await events.next()
        #expect(event2 == .text("call the"))
        let outcome = await dictation.stop()
        #expect(outcome == ended("Call the garage.", complete: true))
        let event3 = await events.next()
        #expect(event3 == .text("Call the garage."))
        let event4 = await events.next()
        #expect(event4 == .ended(ended("Call the garage.", complete: true)))
        let event5 = await events.next()
        #expect(event5 == nil)
    }

    @Test func stopReturnsTheLateLastWords() async throws {
        audio.tail = [2, 3]
        recognizer.lastResult = "call the garage"
        let dictation = make()
        var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
        let started = await events.next()
        #expect(started == .listening)
        async let first = dictation.stop()
        async let second = dictation.stop()
        let outcomes = await [first, second]
        // One of the calls may come after the end; then it has nothing to return.
        #expect(outcomes.contains(ended("call the garage", complete: true)))
        #expect(recognizer.requests.first?.heard == [1, 2, 3])
    }

    @Test func deniedPermissionsReachTheCaller() async throws {
        audio.access = { false }
        #expect(try await events(of: make()) == [.ended(ended("", .microphonePermissionDenied))])
        #expect(recognizer.asked == 0)
        audio.access = { true }
        recognizer.refusal = DictationError.speechPermissionDenied
        #expect(try await events(of: make()) == [.ended(ended("", .speechPermissionDenied))])
        #expect(audio.starts == 0)
    }

    @Test func aFailedAudioStartReachesTheCaller() async throws {
        audio.startFailure = Refusal()
        let received = try await events(of: make())
        #expect(received == [.ended(ended("", .audioFailed(.init(Refusal()))))])
    }

    @Test func timeLimitsFollowTheClock() async throws {
        audio.first = []
        let dictation = make()
        let stream = try await dictation.start()
        while recognizer.requests.isEmpty { await Task.yield() }
        clock.advance(by: .seconds(3))
        #expect(await collect(stream) == [.ended(ended("", .noAudio))])
        #expect(await dictation.stop() == nil)
        #expect(audio.stops == 1)
    }

    @Test func stopDuringThePermissionQuestionCancelsTheStart() async throws {
        let dictation = make()
        audio.access = {
            await dictation.stop()
            return true
        }
        #expect(await collect(try await dictation.start()) == [.ended(ended(""))])
        while audio.stops == 0 { await Task.yield() }
        #expect(audio.starts == 0)
        #expect(recognizer.asked == 0)
        audio.access = { true } // break the test's retain cycle
    }

    @Test func secondStartIsRefused() async throws {
        recognizer.lastResult = "one"
        let dictation = make()
        for run in 1...2 {
            var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
            await #expect(throws: DictationError.alreadyRunning) { try await dictation.start() }
            let started = await events.next()
            #expect(started == .listening)
            #expect(await dictation.stop()?.text == "one")
            #expect(audio.starts == run)
        }
    }

    @Test func aReleaseFailureReachesTheOutcome() async throws {
        audio.releaseFailure = Refusal()
        recognizer.lastResult = "one"
        let dictation = make()
        var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
        let started = await events.next()
        #expect(started == .listening)
        let outcome = await dictation.stop()
        #expect(outcome == ended("one", complete: true, release: .audioFailed(.init(Refusal()))))
    }

    @Test func cancelledReaderClosesTheAudio() async throws {
        let dictation = make()
        let stream = try await dictation.start()
        while recognizer.requests.isEmpty { await Task.yield() }
        let reader = Task { await collect(stream) }
        reader.cancel()
        _ = await reader.value
        while audio.stops == 0 { await Task.yield() }
        #expect(await dictation.stop() == nil)
        #expect(recognizer.requests.last?.cancelled == true)
    }

    @Test func cancelledReaderLeavesTheWordsToAWaitingStop() async throws {
        let dictation = make()
        let stream = try await dictation.start()
        let (copies, copy) = AsyncStream.makeStream(of: DictationEvent.self)
        let reader = Task { for await event in stream { copy.yield(event) } }
        var events = copies.withoutMicrophone.makeAsyncIterator()
        let started = await events.next()
        #expect(started == .listening)
        let stopping = Task { await dictation.stop() }
        // The audio is closed, so only the last result is missing.
        while recognizer.requests.last?.ended != true { await Task.yield() }
        reader.cancel()
        await reader.value
        recognizer.requests.last?.say("call the garage", final: true)
        let outcome = await stopping.value
        #expect(outcome == ended("call the garage", complete: true))
        #expect(await dictation.stop() == nil)
    }

    // MARK: Quick restart

    enum EarlierMicrophone: CaseIterable { case closes, fails, hangs }

    /// Opens the microphone and cancels the reader. The microphone then closes in the background.
    private func cancelAReader(of dictation: Dictation) async throws {
        let stream = try await dictation.start()
        while recognizer.requests.isEmpty { await Task.yield() }
        let reader = Task { for await _ in stream {} }
        reader.cancel()
        await reader.value
        while audio.stops == 0 { await Task.yield() }
    }

    /// Only the first microphone is not released, so a later stop cannot report it.
    private func failTheFirstStop() {
        audio.releaseFailure = Refusal()
        audio.failingStop = 1
    }

    /// The outcome of a run whose permission is denied, while time goes on.
    private func outcomeOfADeniedStart(of dictation: Dictation) async throws -> DictationOutcome? {
        audio.access = { false }
        let stream = try await dictation.start()
        let time = Task { [clock] in
            while !Task.isCancelled {
                clock.advance(by: .milliseconds(10))
                await Task.yield()
            }
        }
        defer { time.cancel() }
        guard case .ended(let outcome) = await collect(stream).last else { return nil }
        return outcome
    }

    private let refused = DictationError.audioFailed(.init(Refusal()))

    /// Without `isAnswered` the permission question of the new start stays open.
    @Test(arguments: EarlierMicrophone.allCases, [false, true])
    func stopAfterAQuickRestartTellsOfTheEarlierMicrophone(_ earlier: EarlierMicrophone, isAnswered: Bool) async throws {
        let closing = Gate(), question = Gate()
        defer { closing.open(); question.open() }
        audio.onStop = { await closing.wait() }
        if earlier == .fails { failTheFirstStop() }
        let dictation = make()
        try await cancelAReader(of: dictation)

        audio.access = {
            await question.wait()
            return true
        }
        if isAnswered { question.open() }
        let next = try await dictation.start()
        while audio.asked == 1 { await Task.yield() }
        let stopping = Task { [audio] in
            let outcome = await dictation.stop()
            return (outcome, audio.closes)
        }
        for _ in 0..<1_000 { await Task.yield() }
        let time = Task { [clock] in
            while earlier == .hangs, !Task.isCancelled {
                clock.advance(by: .milliseconds(10))
                await Task.yield()
            }
        }
        if earlier != .hangs { closing.open() }
        let (outcome, closes) = await stopping.value
        time.cancel()

        let expected = switch earlier {
        case .closes: ended("")
        case .fails: ended("", release: .audioFailed(.init(Refusal())))
        case .hangs: ended("", release: .microphoneDidNotStop)
        }
        #expect(outcome == expected)
        #expect((closes > 0) == (earlier != .hangs), "it waits for the earlier microphone")
        var received: [DictationEvent] = []
        for await event in next { received.append(event) }
        #expect(received == [.ended(expected)], "it never opened a microphone itself")
        #expect(audio.starts == 1)
    }

    @Test func aStartThatFailsAfterACancelledReaderReportsTheEarlierRelease() async throws {
        audio.releaseFailure = Refusal()
        let dictation = make()
        try await cancelAReader(of: dictation)
        audio.access = { false }
        let received = try await events(of: dictation)
        #expect(received == [.ended(ended("", .microphonePermissionDenied, release: .audioFailed(.init(Refusal()))))])
    }

    @Test(arguments: [false, true])
    func aStartThatThrowsKeepsTheEarlierReleaseFailure(isStopped: Bool) async throws {
        failTheFirstStop()
        let dictation = make()
        try await cancelAReader(of: dictation)
        let opening = Gate()
        defer { opening.open() }
        audio.onStart = { await opening.wait() }
        audio.startFailure = Refusal()
        let next = try await dictation.start()
        while audio.starts == 1 { await Task.yield() }
        let stopping = isStopped ? Task { await dictation.stop() } : nil
        for _ in 0..<1_000 { await Task.yield() }
        opening.open()
        #expect(await collect(next) == [.ended(ended("", isStopped ? nil : refused, release: refused))])
        if let stopping { #expect(await stopping.value == ended("", release: refused)) }
    }

    @Test func anUntoldReleaseFailureIsToldOnce() async throws {
        failTheFirstStop()
        recognizer.lastResult = "one"
        let dictation = make()
        try await cancelAReader(of: dictation)
        // A run that opens and closes its own microphone tells it too.
        var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
        let started = await events.next()
        #expect(started == .listening)
        #expect(await dictation.stop() == ended("one", complete: true, release: refused))
        #expect(try await outcomeOfADeniedStart(of: dictation) == ended("", .microphonePermissionDenied))
    }

    @Test func aReleaseFailureInItsOwnOutcomeIsNotRepeated() async throws {
        failTheFirstStop()
        recognizer.lastResult = "one"
        let dictation = make()
        var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
        let started = await events.next()
        #expect(started == .listening)
        #expect(await dictation.stop() == ended("one", complete: true, release: refused))
        #expect(try await outcomeOfADeniedStart(of: dictation) == ended("", .microphonePermissionDenied))
    }

    @Test func everyRunTellsOfAMicrophoneThatIsStillClosing() async throws {
        failTheFirstStop()
        let closing = Gate()
        defer { closing.open() }
        audio.onStop = { await closing.wait() }
        let dictation = make()
        try await cancelAReader(of: dictation)
        for _ in 1...2 {
            let outcome = try await outcomeOfADeniedStart(of: dictation)
            #expect(outcome == ended("", .microphonePermissionDenied, release: .microphoneDidNotStop))
        }
        closing.open()
        while audio.closes == 0 { await Task.yield() }
        let told = try await outcomeOfADeniedStart(of: dictation)
        #expect(told == ended("", .microphonePermissionDenied, release: refused), "it closed, but with a failure")
        let last = try await outcomeOfADeniedStart(of: dictation)
        #expect(last == ended("", .microphonePermissionDenied))
    }

    @Test func aReleaseFailureThatTheAudioReportedOutlivesItsReader() async throws {
        let dictation = make()
        let stream = try await dictation.start()
        while recognizer.requests.isEmpty { await Task.yield() }
        audio.send(.releaseFailed(Refusal()))
        let reader = Task { for await _ in stream {} }
        reader.cancel()
        await reader.value
        let told = try await outcomeOfADeniedStart(of: dictation)
        #expect(told == ended("", .microphonePermissionDenied, release: refused))
        let last = try await outcomeOfADeniedStart(of: dictation)
        #expect(last == ended("", .microphonePermissionDenied))
    }

    @Test func aRestartAfterTheEarlierMicrophoneClosedEndsAsUsual() async throws {
        recognizer.lastResult = "one"
        let dictation = make()
        try await cancelAReader(of: dictation)
        while audio.closes == 0 { await Task.yield() }

        let question = Gate()
        defer { question.open() }
        audio.access = {
            await question.wait()
            return true
        }
        let next = try await dictation.start()
        #expect(await dictation.stop() == ended(""))
        #expect(await collect(next) == [.ended(ended(""))])
        question.open()

        audio.access = { true }
        var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
        let started = await events.next()
        #expect(started == .listening)
        #expect(await dictation.stop() == ended("one", complete: true))
    }

    @Test func anUnansweredQuestionOfACancelledReaderHoldsNobodyUp() async throws {
        let question = Gate()
        defer { question.open() }
        audio.access = {
            await question.wait()
            return true
        }
        let dictation = make()
        let stream = try await dictation.start()
        while audio.asked == 0 { await Task.yield() }
        let reader = Task { for await _ in stream {} }
        reader.cancel()
        await reader.value
        let next = try await dictation.start()
        // The clock stands still, so a stop that waited would not return.
        #expect(await dictation.stop() == ended(""))
        #expect(await collect(next) == [.ended(ended(""))])
        #expect(audio.starts == 0)
    }

    // MARK: Adapters

    @Test func captureEventsThatEndADictation() {
        func error(_ event: CaptureEvent) -> DictationError? {
            guard case .failed(let error) = CaptureAudio.events(from: event).first else { return nil }
            return error as? DictationError
        }
        #expect(error(.interruptionBegan) == .interrupted)
        #expect(error(.routeChanged(.oldDeviceUnavailable)) == .audioDeviceDisconnected)
        #expect(error(.failed(.mediaServicesReset)) == .capture(.mediaServicesReset))
        #expect(CaptureAudio.events(from: .routeChanged(.newDeviceAvailable)).isEmpty)
        #expect(CaptureAudio.events(from: .inputRestarted).isEmpty)
    }

    @Test func aCaptureSummaryKeepsItsTailAndReleaseFailure() throws {
        let failure = CaptureError.sessionReleaseFailed(.init(Refusal()))
        let summary = CaptureSummary(chunkCount: 1, frameCount: 1, isTailComplete: false, sessionReleaseError: failure)
        let events = CaptureAudio.events(from: .stopped(summary))
        try #require(events.count == 2)
        guard case .releaseFailed(let error) = events[0], case .ended(isComplete: false) = events[1] else {
            Issue.record("got \(events)")
            return
        }
        #expect(error as? DictationError == .capture(failure))
    }

    @Test func onDeviceOnlyNeverFallsBackToServers() throws {
        #expect(try AppleSpeechRecognizer.staysOnDevice(only: false, supported: true))
        #expect(try !AppleSpeechRecognizer.staysOnDevice(only: false, supported: false))
        #expect(try AppleSpeechRecognizer.staysOnDevice(only: true, supported: true))
        #expect(throws: DictationError.onDeviceRecognitionUnavailable) {
            try AppleSpeechRecognizer.staysOnDevice(only: true, supported: false)
        }
    }

    @Test func dictationUsesServersUnlessTheAppAsksOtherwise() async throws {
        recognizer.supportsOnDevice = false
        recognizer.lastResult = "one" // Otherwise the stop waits for a clock that stands still.
        let dictation = make()
        var events = try await dictation.start().withoutMicrophone.makeAsyncIterator()
        let first = await events.next()
        #expect(first == .listening)
        #expect(await dictation.stop() == ended("one", complete: true))
        let restricted = Dictation(recognizer: recognizer.onDeviceOnly(), audio: audio, clock: clock)
        let received = try await self.events(of: restricted)
        #expect(received == [.ended(ended("", .onDeviceRecognitionUnavailable))])
    }

    @Test func speechReportsBecomeEvents() {
        let noSpeech = NSError(domain: "kAFAssistantErrorDomain", code: 1110)
        guard case .ended = AppleSpeechRecognizer.events(nil, noSpeech).first else {
            Issue.record("no speech is not an error")
            return
        }
        let both = AppleSpeechRecognizer.events(.init(text: "one"), Refusal())
        guard both.count == 2, case .result = both[0], case .failed = both[1] else {
            Issue.record("the words come before the error, got \(both)")
            return
        }
        #expect(AppleSpeechRecognizer.span([(0, 0), (0, 0)]) == nil)
        #expect(AppleSpeechRecognizer.span([(0.5, 0.2), (1, 0.5)]) == 0.5...1.5)
    }
}
