import Foundation

/// Why: every rule about time and words can be tested without threads, sleeps or a microphone.
/// What: the state of one dictation. `Dictation` calls it on one queue with the current time and
/// takes the resulting events after each call. It never starts or stops audio itself.
/// Test: `DictationCoreTests`
final class DictationCore {
    /// How long each step may take.
    enum Limit {
        static let permission = Duration.seconds(60)
        static let opening = Duration.seconds(8)
        static let firstAudio = Duration.seconds(3)
        /// Digital silence alone counts as audio after this; a Bluetooth input sends it while it opens.
        static let silence = Duration.milliseconds(600)
        static let lastWords = Duration.milliseconds(1200)
        /// Apple plans for one minute per request. A new one takes over before that, in a pause if possible.
        static let quietRollover = Duration.seconds(50)
        static let rollover = Duration.seconds(58)
        static let quiet = Duration.milliseconds(700)
        /// The capture itself waits up to one second for its tail.
        static let release = Duration.seconds(2)
    }

    private enum Phase {
        case authorizing(since: Duration)
        case opening(since: Duration)
        case awaitingAudio(since: Duration)
        case listening
        case finishing(since: Duration)
        /// The text is final; the outcome waits for the microphone to be released.
        case releasing(since: Duration)
        case ended
    }

    private let recognizer: any DictationRecognizer
    /// Brings a request's reports back to the queue, as calls of `recognized`.
    private let report: @Sendable (UUID, RecognitionEvent) -> Void
    /// True while the audio of the run before this one is still closing.
    private var earlierAudioIsOpen: Bool
    /// Why the audio of an earlier run could not be released, until an outcome has told it.
    private(set) var earlierFailure: (any Error)?
    /// Ended before its own audio was opened, so only the earlier audio is waited for.
    private(set) var endedUnopened = false
    private var phase: Phase
    private var transcript = DictationTranscript()
    private var feed = RecognitionFeed()
    private var requestID = UUID()
    private var requestBegan = Duration.zero
    /// When the last result with text came.
    private var heardAt: Duration?
    private var audioClosed = false
    private var microphoneIsOpen = false
    private var tailComplete = false
    private var error: DictationError?
    private var isComplete = false
    private var releaseError: DictationError?
    private var events: [DictationEvent] = []

    init(now: Duration, recognizer: any DictationRecognizer, earlierAudioIsOpen: Bool = false,
         earlierFailure: (any Error)? = nil, report: @escaping @Sendable (UUID, RecognitionEvent) -> Void) {
        phase = .authorizing(since: now)
        self.recognizer = recognizer
        self.earlierAudioIsOpen = earlierAudioIsOpen
        self.earlierFailure = earlierFailure
        self.report = report
    }

    /// True once the caller must close the microphone and then call `released`.
    var isOver: Bool {
        switch phase {
        case .releasing, .ended: true
        default: false
        }
    }

    /// Returns the events since the last call.
    func takeEvents() -> [DictationEvent] {
        defer { events = [] }
        return events
    }

    // MARK: Start

    func authorized(at now: Duration) {
        guard case .authorizing = phase else { return }
        phase = .opening(since: now)
    }

    /// The microphone is open. Call it before the first `append`.
    func opened(at now: Duration) {
        // It can also open after a stop, for the moment until it is closed.
        if case .releasing = phase { reportMicrophone(isOpen: true) }
        guard case .opening = phase else { return }
        reportMicrophone(isOpen: true)
        phase = .awaitingAudio(since: now)
        beginRequest(at: now)
    }

    // MARK: Audio

    func heard(_ event: DictationAudioEvent, at now: Duration) {
        switch event {
        case .samples(let samples):
            guard !audioClosed, !isOver else { return }
            feed.append(samples, at: now)
            if case .awaitingAudio = phase { listenIfAudioArrived(at: now) }
        case .releaseFailed(let error):
            releaseError = .audio(error)
        case .ended(let isComplete):
            closeAudio(.microphoneStopped, isComplete: isComplete, at: now)
        case .failed(let error):
            closeAudio(.audio(error), isComplete: false, at: now)
            // A stopped dictation still waits for its last words.
            if !isOver { self.error = .audio(error) }
        }
    }

    /// The audio stream finished; without a terminal event before it the tail is missing.
    func audioStreamFinished(at now: Duration) { closeAudio(.microphoneStopped, isComplete: false, at: now) }

    /// `error` is why the dictation fails when nobody had stopped it.
    private func closeAudio(_ error: DictationError, isComplete: Bool, at now: Duration) {
        guard !audioClosed, !isOver else { return }
        guard case .finishing = phase else { fail(error, at: now); return }
        audioClosed = true
        tailComplete = isComplete
        feed.endAudio()
    }

    // MARK: Recognition

    func recognized(_ id: UUID, _ event: RecognitionEvent, at now: Duration) {
        guard id == requestID else { return }
        switch phase {
        case .awaitingAudio, .listening, .finishing: break
        case .authorizing, .opening, .releasing, .ended: return
        }
        switch event {
        case .result(let result):
            if !result.text.isEmpty {
                feed.noteText()
                let old = transcript.words
                // Only a pause lets a result start again instead of replacing the text.
                let paused = heardAt.map { now - $0 >= DictationTranscript.pause } ?? false
                heardAt = now
                transcript.observe(result, paused: paused, reported: (now - requestBegan) / .seconds(1))
                if transcript.words != old { events.append(.text(transcript.words)) }
            }
            if result.isFinal { requestEnded(at: now) }
        case .ended:
            requestEnded(at: now)
        case .failed(let error):
            fail(.recognition(error), at: now)
        }
    }

    private func requestEnded(at now: Duration) {
        transcript.closeRequest()
        if audioClosed {
            end(isComplete: tailComplete, at: now)
        } else {
            // Also while finishing: the last sound is still on its way.
            feed.requestEnded()
            beginRequest(at: now)
        }
    }

    private func beginRequest(at now: Duration) {
        let id = UUID()
        requestID = id
        requestBegan = now
        do {
            let request = try recognizer.begin { [report] in report(id, $0) }
            feed.replace(with: request)?.cancel()
        } catch {
            fail(.recognition(error), at: now)
        }
    }

    // MARK: Time

    /// Call often; every time limit is checked here.
    func tick(at now: Duration) {
        switch phase {
        case .authorizing(let since):
            if now - since >= Limit.permission { fail(.permissionTimedOut, at: now) }
        case .opening(let since):
            if now - since >= Limit.opening { fail(.microphoneDidNotStart, at: now) }
        case .awaitingAudio(let since):
            listenIfAudioArrived(at: now)
            if case .awaitingAudio = phase, now - since >= Limit.firstAudio { fail(.noAudio, at: now) }
        case .listening:
            let age = now - requestBegan
            let quiet = feed.voiced.map { now - $0 > Limit.quiet } ?? true
            if age > Limit.rollover || (age > Limit.quietRollover && quiet) {
                transcript.closeRequest()
                beginRequest(at: now)
            }
        case .finishing(let since):
            if now - since >= Limit.lastWords { end(isComplete: false, at: now) }
        case .releasing(let since):
            if now - since >= Limit.release { released(DictationError.microphoneDidNotStop) }
        case .ended:
            break
        }
    }

    private func listenIfAudioArrived(at now: Duration) {
        guard case .awaitingAudio(let since) = phase else { return }
        switch feed.arrival {
        case .nothing: return
        case .silence: guard now - since >= Limit.silence else { return }
        case .signal: break
        }
        phase = .listening
        events.append(.listening)
    }

    // MARK: End

    /// Returns true when the caller must now stop the audio and pass on what remains of it.
    func stop(at now: Duration) -> Bool {
        switch phase {
        case .listening:
            phase = .finishing(since: now)
            return true
        case .authorizing, .opening, .awaitingAudio:
            end(isComplete: false, at: now)
            return false
        case .finishing, .releasing, .ended:
            return false
        }
    }

    func fail(_ error: DictationError, at now: Duration) {
        // Also when the run is over: a start can fail after a stop or after its time limit.
        if let failure = error.releaseFailure { releaseError = failure }
        guard !isOver else { return }
        self.error = error
        end(isComplete: false, at: now)
    }

    private func end(isComplete: Bool, at now: Duration) {
        guard !isOver else { return }
        self.isComplete = isComplete
        feed.cancel()
        if case .authorizing = phase { endedUnopened = true }
        phase = .releasing(since: now)
        // It opened nothing itself, and the permission question may stay unanswered.
        if endedUnopened, !earlierAudioIsOpen { released(nil) }
    }

    /// The audio of an earlier run closed. `error` is why it could not be released. Without `isLast`
    /// another one is still closing.
    func earlierAudioClosed(_ error: (any Error)?, isLast: Bool = true) {
        if let error { earlierFailure = error }
        guard isLast else { return }
        earlierAudioIsOpen = false
        if endedUnopened { released(nil) }
    }

    /// The microphone is closed. `error` is why its audio session could not be released.
    func released(_ error: (any Error)?) {
        guard case .releasing = phase else { return }
        if let error { releaseError = .audio(error) }
        sendOutcome()
    }

    /// Ends without an outcome.
    func abandon() {
        feed.cancel()
        if case .authorizing = phase { endedUnopened = true }
        phase = .ended
    }

    private func reportMicrophone(isOpen: Bool) {
        guard isOpen != microphoneIsOpen else { return }
        microphoneIsOpen = isOpen
        events.append(.microphone(isOpen: isOpen))
    }

    private func sendOutcome() {
        phase = .ended
        if releaseError == nil, let failure = earlierFailure {
            releaseError = .audio(failure)
            earlierFailure = nil
        }
        // After a failed or late release it may still be open; the outcome says so.
        if releaseError == nil { reportMicrophone(isOpen: false) }
        events.append(.ended(DictationOutcome(text: transcript.words, error: error, isComplete: isComplete,
                                              releaseError: releaseError)))
    }
}
