import Testing
@testable import TrustyVoiceKit

/// Drives a `DictationCore` on one thread at made-up times.
private final class Rig: @unchecked Sendable {
    let recognizer = FakeRecognizer()
    var now = Duration.zero
    private(set) var events: [DictationEvent] = []
    private(set) var core: DictationCore!

    init() {
        core = DictationCore(now: .zero, recognizer: recognizer) { [weak self] id, event in
            guard let self else { return }
            core.recognized(id, event, at: now)
            collect()
        }
    }

    var request: FakeRequest { recognizer.lastRequest }
    var outcome: DictationOutcome? {
        if case .ended(let outcome) = events.last { outcome } else { nil }
    }

    func open() {
        core.authorized(at: now)
        core.opened(at: now)
        collect()
    }
    /// Opens the microphone and lets sound 1 arrive.
    func listen() {
        open()
        hear(1)
    }
    func hear(_ numbers: Int...) {
        for number in numbers { core.heard(.samples(sound(number)), at: now) }
        collect()
    }
    func audio(_ event: DictationAudioEvent) {
        core.heard(event, at: now)
        collect()
    }
    func tick(at seconds: Double) {
        // Whole milliseconds, so that a limit is met exactly.
        now = .milliseconds(Int((seconds * 1_000).rounded()))
        core.tick(at: now)
        collect()
    }
    @discardableResult
    func stop() -> Bool {
        defer { collect() }
        return core.stop(at: now)
    }
    func release(_ error: (any Error)? = nil) {
        core.released(error)
        collect()
    }
    private func collect() { events += core.takeEvents().filter { $0.microphone == nil } }
}

private func ended(_ text: String, _ error: DictationError? = nil, complete: Bool = false,
                   release: DictationError? = nil) -> DictationOutcome {
    DictationOutcome(text: text, error: error, isComplete: complete, releaseError: release)
}

struct DictationCoreTests {
    private let rig = Rig()
    private let refused = DictationError.Cause(Refusal())

    @Test func anEndBeforeTheStartWaitsForTheEarlierAudio() {
        func restarted() -> DictationCore {
            DictationCore(now: .zero, recognizer: FakeRecognizer(), earlierAudioIsOpen: true) { _, _ in }
        }
        for failure in [nil, Refusal()] as [Refusal?] {
            let outcome = ended("", release: failure.map { .audioFailed(.init($0)) })
            let before = restarted()
            before.earlierAudioClosed(failure)
            #expect(!before.stop(at: .zero))
            #expect(before.takeEvents() == [.ended(outcome)], "nothing is left to wait for")

            let after = restarted()
            #expect(!after.stop(at: .zero))
            #expect(after.isOver)
            #expect(after.takeEvents().isEmpty)
            after.earlierAudioClosed(failure)
            #expect(after.takeEvents() == [.ended(outcome)])
        }
        let hangs = restarted()
        hangs.fail(.speechPermissionDenied, at: .zero)
        hangs.tick(at: .milliseconds(1_999))
        #expect(hangs.takeEvents().isEmpty)
        hangs.tick(at: .seconds(2))
        #expect(hangs.takeEvents() == [.ended(ended("", .speechPermissionDenied, release: .microphoneDidNotStop))])
    }

    // MARK: Start

    @Test func listeningComesOnlyAfterAudio() {
        rig.open()
        #expect(rig.recognizer.requests.count == 1, "the request is there before the first sound")
        rig.tick(at: 0.5)
        rig.hear(0)
        #expect(rig.events == [], "digital silence")
        rig.hear(1)
        #expect(rig.events == [.listening])
        #expect(rig.request.heard == [0, 1])
    }

    @Test func digitalSilenceCountsAfter600Milliseconds() {
        rig.open()
        rig.hear(0)
        rig.tick(at: 0.59)
        #expect(rig.events == [])
        rig.tick(at: 0.6)
        #expect(rig.events == [.listening])
    }

    @Test func noAudioWithinThreeSecondsIsAnError() {
        rig.open()
        rig.tick(at: 2.9)
        #expect(!rig.core.isOver)
        rig.tick(at: 3)
        rig.release()
        #expect(rig.events == [.ended(ended("", .noAudio))])
    }

    @Test func startLimitsEndTheDictation() {
        rig.tick(at: 59.9)
        #expect(rig.events == [])
        rig.tick(at: 60)
        #expect(rig.outcome == ended("", .permissionTimedOut), "an open question does not hold the outcome")
        let slow = Rig()
        slow.now = .seconds(30)
        slow.core.authorized(at: slow.now)
        slow.tick(at: 37.9)
        #expect(!slow.core.isOver)
        slow.tick(at: 38)
        slow.release()
        #expect(slow.outcome == ended("", .microphoneDidNotStart))
    }

    // MARK: Audio between requests

    @Test func audioAcrossRequestsReachesOneOfThem() {
        rig.listen()
        let first = rig.request
        first.say("one", final: true)
        rig.hear(2, 3)
        first.send(.ended) // A late report of the first ends nothing.
        rig.hear(4)
        #expect(first.heard == [1])
        #expect(first.ended)
        #expect(rig.recognizer.requests.count == 2)
        #expect(rig.request.heard == [2, 3, 4])
    }

    @Test func aRequestWithoutTextGivesItsLastSecondToTheNext() {
        rig.listen()
        for number in 2...15 { rig.hear(number) }
        rig.request.send(.ended)
        rig.hear(16)
        #expect(rig.request.heard == Array(6...16))
    }

    @Test func anEndWithoutTextKeepsTheWordsHeardBefore() {
        rig.listen()
        rig.request.say("book a table for two")
        rig.request.send(.ended)
        rig.request.say("book a table for ten")
        #expect(rig.events.last == .text("book a table for two book a table for ten"))
    }

    // MARK: Silence and rollover

    @Test func silenceNeverEndsDictation() {
        rig.listen()
        for second in 1...300 { rig.tick(at: Double(second)) }
        #expect(rig.events == [.listening])
        rig.request.say("call the garage")
        #expect(rig.events.last == .text("call the garage"))
    }

    @Test func aPauseLetsResultsStartAgain() {
        rig.listen()
        rig.request.say("book a table")
        rig.tick(at: 0.8)
        rig.request.say("call the garage")
        #expect(rig.events.last == .text("book a table call the garage"))
    }

    @Test func requestsRollOverAt50SecondsWhenQuiet() {
        rig.listen()
        let first = rig.request
        first.say("book a table for two")
        rig.tick(at: 50)
        #expect(rig.recognizer.requests.count == 1)
        rig.tick(at: 50.1)
        #expect(rig.recognizer.requests.count == 2)
        #expect(first.cancelled)
        rig.hear(2)
        #expect(rig.request.heard == [2])
        rig.request.say("book a table for ten")
        #expect(rig.events.last == .text("book a table for two book a table for ten"))
        rig.tick(at: 100)
        #expect(rig.recognizer.requests.count == 2, "the time starts again")
    }

    @Test func speechDelaysTheRolloverTo58Seconds() {
        rig.listen()
        for second in stride(from: 50.0, through: 57.5, by: 0.5) {
            rig.tick(at: second)
            rig.hear(5)
        }
        rig.tick(at: 58)
        #expect(rig.recognizer.requests.count == 1)
        rig.hear(5)
        rig.tick(at: 58.1)
        #expect(rig.recognizer.requests.count == 2)
    }

    // MARK: Stop

    @Test func aLastResultAfterASecondIsKept() {
        rig.listen()
        rig.request.say("call the")
        #expect(rig.stop())
        #expect(!rig.stop(), "a second stop changes nothing")
        rig.audio(.ended(isComplete: true))
        #expect(rig.request.ended)
        rig.tick(at: 1)
        rig.request.say("call the garage", final: true)
        rig.release()
        #expect(rig.outcome == ended("call the garage", complete: true))
    }

    @Test func stopWaitsAtMost1200Milliseconds() {
        rig.listen()
        rig.request.say("call the")
        rig.stop()
        rig.audio(.ended(isComplete: true))
        rig.tick(at: 1.19)
        #expect(!rig.core.isOver)
        rig.tick(at: 1.2)
        rig.release()
        #expect(rig.outcome == ended("call the"))
    }

    @Test func soundStillOnItsWayAtTheStopIsHeard() {
        rig.listen()
        rig.stop()
        rig.hear(2)
        #expect(rig.request.heard == [1, 2])
        #expect(!rig.request.ended)
        // The request ends by itself, so a new one hears the last sound.
        rig.request.say("call the", final: true)
        rig.hear(3)
        #expect(rig.request.heard == [3])
        rig.audio(.ended(isComplete: true))
        rig.request.say("garage", final: true)
        rig.release()
        #expect(rig.outcome == ended("call the garage", complete: true))
    }

    @Test func anIncompleteTailReachesTheOutcome() {
        rig.listen()
        rig.stop()
        rig.audio(.ended(isComplete: false))
        rig.request.say("call", final: true)
        rig.release()
        #expect(rig.outcome == ended("call"))
    }

    // MARK: Failures

    @Test func aRecognizerErrorCarriesTheWords() {
        for stopped in [false, true] {
            let rig = Rig()
            rig.listen()
            rig.request.say("call the garage")
            if stopped { rig.stop() }
            rig.request.send(.failed(Refusal()))
            rig.release()
            #expect(rig.outcome == ended("call the garage", .recognitionFailed(refused)))
        }
    }

    @Test func audioFailuresCarryTheWords() {
        let cases: [(DictationAudioEvent, DictationError)] = [
            (.failed(DictationError.interrupted), .interrupted), (.failed(Refusal()), .audioFailed(refused)),
            (.ended(isComplete: true), .microphoneStopped)
        ]
        for (event, error) in cases {
            let rig = Rig()
            rig.listen()
            rig.request.say("call the garage")
            rig.audio(event)
            #expect(rig.request.cancelled)
            rig.release()
            #expect(rig.outcome == ended("call the garage", error))
        }
    }

    @Test func anAudioFailureAfterTheStopStillWaitsForTheLastWords() {
        rig.listen()
        rig.stop()
        rig.audio(.failed(DictationError.interrupted))
        #expect(rig.request.ended)
        rig.request.say("call the garage", final: true)
        rig.release()
        #expect(rig.outcome == ended("call the garage", .interrupted))
    }

    @Test func aRequestThatCannotBeginCarriesTheWords() {
        rig.listen()
        rig.request.say("call the garage")
        rig.recognizer.beginFailure = Refusal()
        rig.tick(at: 51)
        rig.release()
        #expect(rig.outcome == ended("call the garage", .recognitionFailed(refused)))
    }

    @Test func aStartThatFailsLateReportsItsReleaseFailure() {
        let cause = CaptureError.Cause(Refusal())
        let failure = DictationError.capture(.startFailed(cause, sessionRelease: cause))
        for stopped in [true, false] {
            let rig = Rig()
            rig.core.authorized(at: .zero)
            if stopped { rig.stop() } else { rig.tick(at: 8) }
            rig.core.fail(failure, at: rig.now)
            rig.release()
            #expect(rig.outcome == ended("", stopped ? nil : .microphoneDidNotStart,
                                         release: .capture(.sessionReleaseFailed(cause))))
        }
    }

    @Test func releaseFailuresReachTheOutcome() {
        rig.listen()
        rig.audio(.releaseFailed(Refusal()))
        rig.audio(.failed(DictationError.interrupted))
        rig.release()
        #expect(rig.outcome == ended("", .interrupted, release: .audioFailed(refused)))
        let stuck = Rig()
        stuck.listen()
        stuck.request.send(.failed(Refusal()))
        stuck.tick(at: 2)
        #expect(stuck.outcome == ended("", .recognitionFailed(refused), release: .microphoneDidNotStop))
    }
}
