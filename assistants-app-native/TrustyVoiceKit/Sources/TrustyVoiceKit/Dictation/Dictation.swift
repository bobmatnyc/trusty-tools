import Foundation

/// Why: both Trusty voice apps need dictation that keeps every word, and each sends in its own way.
/// What: one dictation at a time, delivered as an ordered stream of `DictationEvent`. Creating it
/// records nothing, activates no audio and asks for no permission. Silence never ends it. It only
/// returns text; the app decides what to do with it. Keep a reference to it while it runs:
/// releasing it ends the stream without an outcome. The app's Info.plist must carry
/// `NSMicrophoneUsageDescription` and `NSSpeechRecognitionUsageDescription`.
///
///     let dictation = Dictation(recognizer: AppleSpeechRecognizer(locale: locale))
///     let events = try await dictation.start()
///     for await event in events { ... }          // in one task
///     let outcome = await dictation.stop()       // from another
///
/// Test: `DictationTests`; the rules live in `DictationCore`.
public final class Dictation: @unchecked Sendable {
    private struct Run {
        let id: UUID
        let core: DictationCore
        let output: AsyncStream<DictationEvent>.Continuation
        /// Asks for permission, opens the audio and reads it. Its value is a release failure that the
        /// audio or its failed start reported itself.
        let audio: Task<(any Error)?, Never>
        let ticker: Task<Void, Never>
        /// Fetches the end of the audio after `stop()`. Its value is a release failure.
        var tail: Task<(any Error)?, Never>?
        var isReleasing = false
        /// Callers waiting in `stop()`.
        var stopping: [CheckedContinuation<DictationOutcome?, Never>] = []
    }

    private static let interval = Duration.milliseconds(65)
    private let recognizer: any DictationRecognizer
    private let audio: any DictationAudio
    private let clock: any DictationClock
    private let queue = DispatchQueue(label: "TrustyVoiceKit.dictation", qos: .userInitiated)
    // All four are accessed only on queue.
    private var run: Run?
    /// Closes the audio of the last run. The next run opens its own only after it.
    private var release: Task<Void, Never>?
    /// The last run that got as far as opening its audio, until that is closed. The others may wait for
    /// a permission question that nobody answers.
    private var closing: UUID?
    /// Why audio could not be released, when no outcome has told it. The next run takes it over.
    private var untold: (any Error)?

    /// Dictates from `capture`, whose `AudioSessionPolicy` says who owns the audio session.
    public convenience init(recognizer: any DictationRecognizer, capture: StreamingCapture = StreamingCapture()) {
        self.init(recognizer: recognizer, audio: CaptureAudio(capture: capture))
    }

    /// Dictates from audio that the app provides.
    public convenience init(recognizer: any DictationRecognizer, audio: any DictationAudio) {
        self.init(recognizer: recognizer, audio: audio, clock: SystemDictationClock())
    }

    init(recognizer: any DictationRecognizer, audio: any DictationAudio, clock: any DictationClock) {
        self.recognizer = recognizer
        self.audio = audio
        self.clock = clock
    }

    deinit {
        guard let run else { return }
        run.core.abandon()
        run.audio.cancel()
        run.ticker.cancel()
        run.output.finish()
        run.stopping.forEach { $0.resume(returning: nil) }
    }

    /// Why: the first word is lost when an app looks ready before audio arrives.
    /// What: returns at once and asks for permission, opens the microphone and starts recognition in
    /// the background. Every result and every failure, denied permission included, comes through the
    /// stream. Its last event is `ended`. Cancelling the task that reads the stream discards the
    /// dictation and its text, unless a `stop()` already waits for them. Throws only
    /// `DictationError.alreadyRunning`.
    /// Test: `listeningComesOnlyAfterAudio`, `deniedPermissionsReachTheCaller`, `secondStartIsRefused`,
    /// `cancelledReaderClosesTheAudio`, `cancelledReaderLeavesTheWordsToAWaitingStop`
    public func start() async throws -> AsyncStream<DictationEvent> {
        try await withCheckedThrowingContinuation { continuation in
            queue.async { [self] in continuation.resume(with: Result { try open() }) }
        }
    }

    /// Why: the last words are still on their way when the user taps stop.
    /// What: passes on the remaining audio, waits at most 1.2 seconds for the last result and then for
    /// the microphone to close, and returns the outcome that also ends the stream. Before
    /// `listening` it cancels the start, and waits for the microphone of the run before when that is
    /// still closing. Returns nil when nothing was running. Concurrent calls return the same outcome.
    /// Test: `stopReturnsTheLateLastWords`, `stopWaitsAtMost1200Milliseconds`,
    /// `stopDuringThePermissionQuestionCancelsTheStart`, `stopAfterAQuickRestartTellsOfTheEarlierMicrophone`
    @discardableResult
    public func stop() async -> DictationOutcome? {
        await withCheckedContinuation { continuation in
            queue.async { [self] in
                guard let core = run?.core else { continuation.resume(returning: nil); return }
                run?.stopping.append(continuation)
                if core.stop(at: clock.now) {
                    run?.tail = Task { [audio] in await audio.stop() }
                }
                settle()
            }
        }
    }

    // MARK: On queue

    private func open() throws -> AsyncStream<DictationEvent> {
        guard run == nil else { throw DictationError.alreadyRunning }
        let id = UUID()
        let (stream, output) = AsyncStream.makeStream(of: DictationEvent.self, bufferingPolicy: .unbounded)
        let core = DictationCore(now: clock.now, recognizer: recognizer,
                                 earlierAudioIsOpen: closing != nil,
                                 earlierFailure: untold) { [weak self] request, event in
            self?.enqueue(id) { core, now in core.recognized(request, event, at: now) }
        }
        untold = nil
        run = Run(id: id, core: core, output: output, audio: listen(id, after: release), ticker: tick(id))
        output.onTermination = { [weak self] reason in
            guard case .cancelled = reason else { return }
            self?.queue.async { [weak self] in self?.abandon(id) }
        }
        return stream
    }

    private func listen(_ id: UUID, after release: Task<Void, Never>?) -> Task<(any Error)?, Never> {
        Task { [weak self, audio, recognizer] in
            var releaseFailure: (any Error)?
            do {
                guard await audio.requestAccess() else { throw DictationError.microphonePermissionDenied }
                try Task.checkCancellation()
                do { try await recognizer.requestAccess() } catch { throw DictationError.recognition(error) }
                try Task.checkCancellation()
                guard await self?.authorize(id) == true else { throw CancellationError() }
                await release?.value
                try Task.checkCancellation()
                let events = try await audio.start()
                self?.enqueue(id) { core, now in core.opened(at: now) }
                for await event in events {
                    // The run may be over, so the core alone would lose it.
                    if case .releaseFailed(let error) = event { releaseFailure = error }
                    self?.enqueue(id) { core, now in core.heard(event, at: now) }
                }
                self?.enqueue(id) { core, now in core.audioStreamFinished(at: now) }
            } catch {
                let failure = DictationError.audio(error)
                self?.enqueue(id) { core, now in core.fail(failure, at: now) }
                releaseFailure = failure.releaseFailure ?? releaseFailure
            }
            return releaseFailure
        }
    }

    /// Returns false when run `id` is over. The core knows of the permission before the audio opens, so a
    /// run that ends while authorizing has opened nothing.
    private func authorize(_ id: UUID) async -> Bool {
        await withCheckedContinuation { continuation in
            queue.async { [self] in
                guard let run, run.id == id else { continuation.resume(returning: false); return }
                run.core.authorized(at: clock.now)
                continuation.resume(returning: !run.core.isOver)
            }
        }
    }

    private func tick(_ id: UUID) -> Task<Void, Never> {
        Task { [weak self, clock] in
            while true {
                do { try await clock.sleep(for: Self.interval) } catch { return }
                guard let self else { return }
                enqueue(id) { core, now in core.tick(at: now) }
            }
        }
    }

    /// Runs `work` on the queue, in the order of the calls, unless run `id` is over.
    private func enqueue(_ id: UUID, _ work: @escaping @Sendable (DictationCore, Duration) -> Void) {
        queue.async { [weak self] in
            guard let self, let run, run.id == id else { return }
            work(run.core, clock.now)
            settle()
        }
    }

    /// Passes on what the core decided.
    private func settle() {
        guard let core = run?.core else { return }
        if core.isOver { closeAudio() }
        for event in core.takeEvents() {
            run?.output.yield(event)
            if case .ended(let outcome) = event { finish(outcome) }
        }
    }

    /// Closes the audio in the background and reports it to the core, if the run still waits for it.
    private func closeAudio() {
        guard let run, !run.isReleasing else { return }
        self.run?.isReleasing = true
        run.audio.cancel()
        let id = run.id, tail = run.tail, listener = run.audio, earlier = release
        let endedUnopened = run.core.endedUnopened
        release = Task { [weak self, audio] in
            // A run that ended while authorizing has not waited for the audio before it.
            await earlier?.value
            let tailFailure = await tail?.value
            // An `audio.start()` that is still under way ends first, so `stop()` cannot miss it.
            let reported = await listener.value
            let failure = await audio.stop() ?? tailFailure ?? reported
            // It had nothing to release, and its core waits only for the earlier audio.
            if endedUnopened { return }
            // The next run opens its audio only after this, so it knows of the failure by then.
            await self?.audioClosed(id, failure)
        }
        if !endedUnopened { closing = id }
    }

    /// The audio of run `id` closed. Its own outcome tells the failure, or else that of a later run.
    private func audioClosed(_ id: UUID, _ failure: (any Error)?) async {
        await withCheckedContinuation { continuation in
            queue.async { [self] in
                let isLast = closing == id
                if isLast { closing = nil }
                if let run {
                    if run.id == id {
                        run.core.released(failure)
                    } else {
                        run.core.earlierAudioClosed(failure, isLast: isLast)
                    }
                    settle()
                } else if let failure {
                    untold = failure
                }
                continuation.resume()
            }
        }
    }

    private func finish(_ outcome: DictationOutcome?) {
        guard let ended = run else { return }
        run = nil
        untold = ended.core.earlierFailure
        ended.ticker.cancel()
        ended.output.finish()
        ended.stopping.forEach { $0.resume(returning: outcome) }
    }

    /// The reader is gone. The run goes on for a caller that waits in `stop()`; without one
    /// nobody can take the text.
    private func abandon(_ id: UUID) {
        guard let run, run.id == id, run.stopping.isEmpty else { return }
        run.core.abandon()
        closeAudio()
        finish(nil)
    }
}
