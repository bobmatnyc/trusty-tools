import Foundation

/// Why: both Trusty voice apps hold a spoken conversation, each with its own voice, replies and sending.
/// What: one conversation at a time. It listens, hands out each turn of the user after `turnSilence`,
/// speaks the replies the app gives it, lets the user interrupt them, and listens again. It never sends
/// anything and never writes a reply. Creating it records nothing, activates no audio and asks for no
/// permission. Keep a reference to it while it runs: releasing it ends the stream without an outcome.
/// The app's Info.plist must carry `NSMicrophoneUsageDescription` and `NSSpeechRecognitionUsageDescription`.
///
///     let conversation = VoiceConversation(recognizer: AppleSpeechRecognizer(locale: locale),
///                                          speech: AppleSpeechSource(locale: locale))
///     for await event in try await conversation.start() {
///         if case .turn(let turn) = event { try await conversation.speak(answer(turn.text)) }
///     }
///
/// On a Mac it also hears what the user dictates into another app, and hands it out as a turn. An app for the Mac takes
/// `PausingConversation`.
///
/// Test: `VoiceConversationTests`; the rules live in `ConversationCore`.
public final class VoiceConversation: @unchecked Sendable {
    /// The silence that ends a turn, unless the app sets its own.
    public static let defaultTurnSilence = Duration.milliseconds(1350)

    /// Brings work to the queue without holding the conversation. A strong reference on another thread, however
    /// brief, could be the last one: `deinit` would then run on the player's own callback thread.
    private final class Mailbox: @unchecked Sendable {
        let queue = DispatchQueue(label: "TrustyVoiceKit.conversation", qos: .userInitiated)
        /// Set in `init`, then read only on `queue`.
        weak var owner: VoiceConversation?

        /// Runs `work` in the order of the calls, unless run `id` is over.
        func enqueue(_ id: UUID, _ work: @escaping @Sendable (ConversationCore, Duration) -> Void) {
            queue.async { [self] in owner?.perform(id, work) }
        }

        /// Throws when run `id` ended during the permission questions. After it returned, the end of the run
        /// waits for the microphone and closes it.
        func authorize(_ id: UUID) async throws {
            let goesOn = await withCheckedContinuation { continuation in
                queue.async { [self] in
                    var goesOn = false
                    owner?.perform(id) { core, now in
                        core.authorized(at: now)
                        goesOn = !core.isOver
                    }
                    continuation.resume(returning: goesOn)
                }
            }
            guard goesOn else { throw CancellationError() }
        }
    }

    private struct Run {
        let id: UUID
        let core: ConversationCore
        let output: AsyncStream<ConversationEvent>.Continuation
        /// Asks for permission, opens the audio and reads it.
        let audio: Task<Void, Never>
        let ticker: Task<Void, Never>
        /// Reads the parts of the reply, and the audio of one part.
        var parts: Task<Void, Never>?
        var fetch: Task<Void, Never>?
        var isReleasing = false
        /// The reader of the stream was cancelled.
        var isAbandoned = false
        /// Callers waiting in `stop()`.
        var stopping: [CheckedContinuation<ConversationOutcome?, Never>] = []
    }

    private static let interval = Duration.milliseconds(65)
    private let recognizer: any DictationRecognizer
    private let speech: any SpeechSource
    private let audio: any VoiceAudio
    private let clock: any DictationClock
    /// The silence that ends a turn.
    public let turnSilence: Duration
    /// Whether a turn with these words leaves a reply that has not played alone.
    public let keepsReply: @Sendable (String) -> Bool
    private let mailbox = Mailbox()
    private let feed = SoundFeed()
    private var queue: DispatchQueue { mailbox.queue }
    /// All player calls run here, in order. They can wait for a microphone that restarts, and neither the
    /// conversation nor its time limits may wait with them.
    private let player = DispatchQueue(label: "TrustyVoiceKit.conversation.player", qos: .userInitiated)
    // All are accessed only on queue.
    private var run: Run?
    /// Outcome of a run whose reader was cancelled, kept for the next `stop()`.
    private var unclaimed: ConversationOutcome?
    /// Closes the audio of the last run. The next run opens its own only after it.
    private var release: Task<Void, Never>?

    /// `session` says who owns the audio session. With `appOwned` the app activates `.playAndRecord`,
    /// best with the mode `.voiceChat`, before `start()` and releases it after `ended`.
    /// Speech is recognised on the device only. When the device cannot do that for the locale, the
    /// conversation ends with `.listening(.onDeviceRecognitionUnavailable)` before the microphone opens,
    /// unless `allowsServerRecognition` lets the recognizer send audio to its servers.
    /// `turnSilence` is the silence that ends a turn. Keep it under 2.5 s: a reply waits only 3 s for words
    /// that no longer change, and then hands them out as a turn that is not complete.
    /// `keepsReply` names turns that the app will not answer. Such a turn does not replace a reply that has not
    /// played. It is asked on the conversation's own queue and must return at once.
    /// `echo` says how the conversation avoids hearing itself, for a device on which echo cancellation does not start.
    public convenience init(recognizer: any DictationRecognizer, speech: any SpeechSource,
                            session: AudioSessionPolicy = .managed(.conversation),
                            turnSilence: Duration = VoiceConversation.defaultTurnSilence,
                            allowsServerRecognition: Bool = false,
                            keepsReply: @escaping @Sendable (String) -> Bool = { _ in false },
                            echo: EchoHandling = .systemRemoval) {
        self.init(recognizer: recognizer, speech: speech,
                  audio: EngineVoiceAudio(session: session, sampleRate: speech.sampleRate, echo: echo),
                  clock: SystemDictationClock(), turnSilence: turnSilence,
                  allowsServerRecognition: allowsServerRecognition, keepsReply: keepsReply)
    }

    init(recognizer: any DictationRecognizer, speech: any SpeechSource, audio: any VoiceAudio,
         clock: any DictationClock, turnSilence: Duration = VoiceConversation.defaultTurnSilence,
         allowsServerRecognition: Bool = false, keepsReply: @escaping @Sendable (String) -> Bool = { _ in false }) {
        self.recognizer = allowsServerRecognition ? recognizer : recognizer.onDeviceOnly()
        self.speech = speech
        self.audio = audio
        self.clock = clock
        self.turnSilence = turnSilence
        self.keepsReply = keepsReply
        mailbox.owner = self
    }

    deinit {
        guard let run else { return }
        run.core.abandon()
        // The audio closes when its reader is cancelled.
        player.async { [audio] in audio.stopPlayback() }
        run.audio.cancel()
        run.ticker.cancel()
        run.parts?.cancel()
        run.fetch?.cancel()
        run.output.finish()
        run.stopping.forEach { $0.resume(returning: nil) }
    }

    /// Why: the first word is lost when an app looks ready before audio arrives.
    /// What: returns at once; permission, microphone and recognition follow in the background. Every
    /// result and every failure comes through the stream, and `ended` is its last event. Cancelling the
    /// task that reads the stream ends the conversation; call `stop()` then to wait until the audio is
    /// closed and to learn of a release failure, which a new start discards. After the end the app can
    /// start again, also after an interruption. Throws only `ConversationError.alreadyRunning`.
    /// Test: `nothingHappensBeforeTheStart`, `manyTurnsFollowOneStart`,
    /// `anInterruptionEndsEverythingAndAllowsAnotherStart`, `aCancelledReaderClosesEverything`
    ///
    /// With a `phrase` the conversation first waits: `waiting` comes instead of `listening`, and `listening`
    /// follows when the user has said the phrase at the start of a sentence. The words after it are the first
    /// turn. What is said before it is dropped. Such a run is recognised on the device only, whatever
    /// `allowsServerRecognition` says. The wait has no end of its own; a later start waits only if it gets a phrase.
    /// Test: `theWaitAndTheFirstTurnReachTheCaller`, `aWaitNeverUsesServers`
    public func start(waitingFor phrase: WakePhrase? = nil) async throws -> AsyncStream<ConversationEvent> {
        try await onQueue { [self] in try open(phrase) }
    }

    /// Why: a reply is often still being written when its first sentence can be spoken.
    /// What: speaks the parts in order, each as one request to the speech source, and returns at once;
    /// `replyEnded` tells the end. Sentences make good parts; `SpokenText` makes them from growing text.
    /// The microphone listens for turns until the reply plays, and a reply waits for a turn that the user
    /// has begun. A complete turn replaces it (`.replaced`), unless `keepsReply` names its words. Finish `parts`, or the reply lasts until `stopReply()`.
    /// Throws `ConversationError.notRunning` or `.replyInProgress`.
    /// Test: `aReplyIsSpokenInOrderAndListeningReturns`, `callsWithoutAConversationAreRefused`
    public func speak(_ parts: AsyncStream<String>) async throws {
        try await onQueue { [self] in
            guard let run else { throw ConversationError.notRunning }
            let reply = try run.core.beginReply()
            let id = run.id
            self.run?.parts = Task { [mailbox] in
                for await part in parts {
                    mailbox.enqueue(id) { core, now in core.offer(part, to: reply, at: now) }
                }
                mailbox.enqueue(id) { core, now in core.closeReply(reply, at: now) }
            }
        }
    }

    /// Speaks a complete reply, sentence by sentence.
    public func speak(_ text: String) async throws {
        var sentences = SpokenText()
        let (parts, writer) = AsyncStream.makeStream(of: String.self)
        for part in sentences.take(text, isFinal: true) { writer.yield(part) }
        writer.finish()
        try await speak(parts)
    }

    /// Why: a tap may silence a reply without ending the conversation.
    /// What: ends the reply at once and listens. Does nothing without a reply.
    /// Test: `stopReplyListensAtOnce`
    public func stopReply() async {
        await withCheckedContinuation { continuation in
            queue.async { [self] in
                run?.core.stopReply(at: clock.now)
                settle()
                continuation.resume()
            }
        }
    }

    /// Why: `ended` comes only after the audio is closed, up to 2 s after a failure, and an app that sends turns
    /// by itself must not send one in that time.
    /// What: false from the moment a run is over, before any event says so.
    /// Test: `aLostDeviceEndsTheRunBeforeTheOutcome`
    public var isRunning: Bool {
        get async {
            await withCheckedContinuation { continuation in
                queue.async { [self] in continuation.resume(returning: run.map { !$0.core.isOver } ?? false) }
            }
        }
    }

    /// Why: a caller must know that the microphone and the player are off.
    /// What: ends recognition and playback in every state, sends the words so far as a turn that is not
    /// complete, and returns once the audio is closed, after at most two seconds. The outcome is that of
    /// `ended`. After a cancelled reader the first call returns that run's outcome. Returns nil when
    /// nothing was running. Concurrent calls return the same outcome.
    /// Test: `stopEndsEveryState`, `stopKeepsTheWordsSoFar`, `stopDuringThePermissionQuestionReturns`,
    /// `stopAfterACancelledReaderWaitsAndReportsTheRelease`, `aBlockedPlayerDoesNotHoldStop`,
    /// `stopDuringANewStartWaitsForTheEarlierMicrophone`
    @discardableResult
    public func stop() async -> ConversationOutcome? {
        await withCheckedContinuation { continuation in
            queue.async { [self] in
                guard let core = run?.core else {
                    continuation.resume(returning: unclaimed)
                    unclaimed = nil
                    return
                }
                run?.stopping.append(continuation)
                core.stop(at: clock.now)
                settle()
            }
        }
    }

    /// Why: after two seconds `ended` and `stop()` no longer wait and report `microphoneDidNotStop`, while the audio goes on
    /// closing. An app that shares the microphone must know when that is over.
    /// What: returns when the audio of the last run has finished closing, at once when nothing is closing. It has no time
    /// limit and changes nothing.
    /// Test: `aMicrophoneThatClosesLateCanBeAwaited`
    public func waitUntilClosed() async {
        let closing = await withCheckedContinuation { (continuation: CheckedContinuation<Task<Void, Never>?, Never>) in
            queue.async { [self] in continuation.resume(returning: release) }
        }
        await closing?.value
    }

    /// Why: an app tells the user before the first reply that the speaker is muted.
    /// What: the output as it is now. During a run it is at most one tick old, and `.microphone(isOpen: true)` comes after its
    /// first reading. Without a run it can be old or unknown.
    /// Test: `theOutputIsKnownAtTheStart`
    public var output: VoiceOutput { audio.output }

    /// Why: an app shows a wave of the voice, and the conversation holds the only microphone and player.
    /// What: the user's sound in the user's turn, and the reply's sound at the time it is heard. One reader at a time: a
    /// new call ends the stream of the one before. The stream lasts over several runs and is silent between them. Call it
    /// before `start()`. It changes nothing in the conversation.
    /// Test: `VoiceSoundTests`
    public func sounds() -> AsyncStream<VoiceSound> { feed.open() }

    private func onQueue<T: Sendable>(_ work: @escaping @Sendable () throws -> T) async throws -> T {
        try await withCheckedThrowingContinuation { continuation in
            queue.async { continuation.resume(with: Result(catching: work)) }
        }
    }

    // MARK: On queue

    private func open(_ phrase: WakePhrase?) throws -> AsyncStream<ConversationEvent> {
        if let run, run.isAbandoned, run.stopping.isEmpty { finish(nil) }
        guard run == nil else { throw ConversationError.alreadyRunning }
        unclaimed = nil
        let id = UUID()
        let (stream, output) = AsyncStream.makeStream(of: ConversationEvent.self, bufferingPolicy: .unbounded)
        let recognizer = phrase == nil ? recognizer : recognizer.onDeviceOnly()
        let core = ConversationCore(now: clock.now, sampleRate: speech.sampleRate, recognizer: recognizer,
                                    earlierAudioIsOpen: release != nil, turnSilence: turnSilence,
                                    phrase: phrase, keepsReply: keepsReply,
                                    output: { [audio] in audio.output }, latency: { [audio] in audio.latency }) { [mailbox] request, event in
            mailbox.enqueue(id) { core, now in core.recognized(request, event, at: now) }
        }
        if let release {
            Task { [mailbox] in
                await release.value
                mailbox.enqueue(id) { core, _ in core.earlierAudioClosed() }
            }
        }
        run = Run(id: id, core: core, output: output, audio: listen(id, with: recognizer, after: release), ticker: tick(id))
        output.onTermination = { [weak self] reason in
            guard case .cancelled = reason else { return }
            self?.queue.async { [weak self] in self?.abandon(id) }
        }
        return stream
    }

    private func listen(_ id: UUID, with recognizer: any DictationRecognizer,
                        after release: Task<Void, Never>?) -> Task<Void, Never> {
        Task { [mailbox, audio, feed] in
            do {
                guard await audio.requestAccess() else { throw DictationError.microphonePermissionDenied }
                try Task.checkCancellation()
                do { try await recognizer.requestAccess() } catch { throw DictationError.recognition(error) }
                try Task.checkCancellation()
                try await mailbox.authorize(id)
                await release?.value
                try Task.checkCancellation()
                let events = try await audio.start()
                mailbox.enqueue(id) { core, now in core.opened(at: now) }
                for await event in events {
                    mailbox.enqueue(id) { core, now in
                        core.heard(event, at: now)
                        if case .samples(let samples) = event, core.speaker == .user {
                            feed.show(.user, samples, rate: StreamingCapture.sampleRate)
                        }
                    }
                }
                mailbox.enqueue(id) { core, now in core.fail(.listening(.microphoneStopped), at: now) }
            } catch {
                mailbox.enqueue(id) { core, now in core.fail(.wrap(error), at: now) }
            }
        }
    }

    private func tick(_ id: UUID) -> Task<Void, Never> {
        Task { [mailbox, clock] in
            while true {
                do { try await clock.sleep(for: Self.interval) } catch { return }
                mailbox.enqueue(id) { core, now in core.tick(at: now) }
            }
        }
    }

    private func perform(_ id: UUID, _ work: (ConversationCore, Duration) -> Void) {
        guard let run, run.id == id else { return }
        work(run.core, clock.now)
        settle()
    }

    /// Carries out what the core decided and passes its events on.
    private func settle() {
        guard let core = run?.core else { return }
        core.takeCommands().forEach(carryOut)
        if core.isOver { closeAudio() }
        for event in core.takeEvents() {
            run?.output.yield(event)
            if case .replyEnded = event {
                run?.parts?.cancel()
                run?.parts = nil
            }
            if case .ended(let outcome) = event { finish(outcome) }
        }
    }

    private func carryOut(_ command: ConversationCore.Command) {
        guard let id = run?.id else { return }
        switch command {
        case .fetch(let part, let text): run?.fetch = fetch(id, part, text)
        case .cancelFetch:
            run?.fetch?.cancel()
            run?.fetch = nil
        case .play(let reply, let samples):
            player.async { [audio, mailbox, feed, rate = speech.sampleRate] in
                do {
                    for piece in feed.pieces(of: samples, rate: rate) {
                        try audio.play(piece) { wasHeard in
                            mailbox.enqueue(id) { core, now in
                                if wasHeard, core.speaker == .assistant { feed.show(.assistant, piece, rate: rate) }
                                core.played(piece.count, of: reply, wasHeard: wasHeard, at: now)
                            }
                        }
                    }
                } catch {
                    mailbox.enqueue(id) { core, now in core.playbackFailed(error, of: reply, at: now) }
                }
            }
        case .pausePlayer: player.async { [audio] in audio.pausePlayback() }
        case .resumePlayer: player.async { [audio] in audio.resumePlayback() }
        case .stopPlayer: player.async { [audio] in audio.stopPlayback() }
        }
    }

    private func fetch(_ id: UUID, _ part: UUID, _ text: String) -> Task<Void, Never> {
        Task { [mailbox, speech] in
            do {
                for try await samples in speech.audio(for: text) {
                    mailbox.enqueue(id) { core, now in core.speech(samples, for: part, at: now) }
                }
                mailbox.enqueue(id) { core, now in core.speechEnded(part, error: nil, at: now) }
            } catch {
                mailbox.enqueue(id) { core, now in core.speechEnded(part, error: error, at: now) }
            }
        }
    }

    /// Closes the audio in the background and reports it to the core, if the run still waits for it.
    private func closeAudio() {
        guard let run, !run.isReleasing else { return }
        self.run?.isReleasing = true
        run.audio.cancel()
        // It never opens the microphone, and its permission question may stay unanswered.
        if run.core.endedUnopened { return }
        let id = run.id, listener = run.audio
        release = Task { [mailbox, audio, player] in
            // An `audio.start()` that is still under way ends first, so `stop()` cannot miss it.
            await listener.value
            let failure = await audio.stop()
            // A late player call must not reach the next run.
            await withCheckedContinuation { continuation in player.async { continuation.resume() } }
            mailbox.enqueue(id) { core, _ in core.released(failure) }
        }
    }

    private func finish(_ outcome: ConversationOutcome?) {
        guard let ended = run else { return }
        run = nil
        if ended.isAbandoned, ended.stopping.isEmpty { unclaimed = outcome }
        ended.ticker.cancel()
        ended.parts?.cancel()
        ended.fetch?.cancel()
        ended.output.finish()
        ended.stopping.forEach { $0.resume(returning: outcome) }
    }

    /// The reader is gone. The run ends as after `stop()`, which can still fetch the outcome.
    private func abandon(_ id: UUID) {
        guard let run, run.id == id, run.stopping.isEmpty else { return }
        self.run?.isAbandoned = true
        run.core.stop(at: clock.now)
        settle()
    }
}
