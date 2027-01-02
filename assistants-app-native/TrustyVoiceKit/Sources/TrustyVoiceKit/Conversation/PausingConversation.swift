import Foundation

/// Why: on a Mac the user dictates into another app while the conversation is on, and those words are not for the assistant.
/// What: a `VoiceConversation` that closes its microphone while another app records. It looks four times a second, also
/// before it opens the microphone and right before it hands out a turn. When somebody records, `paused` comes, the reply ends with `.stopped`, the words so far are dropped, and
/// `listening` comes when nobody else records. The events are those of `VoiceConversation`, and `ended` is the last one.
/// When the system does not say who records, the conversation ends with `.recordersUnreadable`. With the usual `echo` it does not
/// start without the echo removal of the system. It recognizes speech on this Mac only.
/// It sees other apps only: this app may have no second microphone open. End it with `stop()`; a running conversation keeps
/// itself alive until then, or until the reader of the stream is gone.
/// Test: `PausingConversationTests`
public actor PausingConversation {
    static let interval = Duration.milliseconds(250)

    private let conversation: VoiceConversation
    private let recorders: any RecorderWatch
    private let clock: any DictationClock
    private var running: Task<Void, Never>?
    private var isStopping = false
    /// Ends the running conversation for `stop()`. The next run waits for it, so that it cannot end that one.
    private var stopper: Task<Void, Never>?
    /// Waits in a pause; `stop()` ends the wait.
    private var sleeper: Task<Void, Never>?
    /// Set from the look that found somebody until the microphone is open again.
    private var pausedBy: OtherRecorder?
    /// The microphone is closing for a pause or a failure, so what still comes from this run does not count.
    private var isCutting = false
    private var failure: ConversationError?

    #if os(macOS)
    /// `turnSilence`, `keepsReply` and `echo` are those of `VoiceConversation`. macOS 14 has no calls that say who records, so there
    /// is no such conversation there. The type itself is known there, so an app can keep one in a property.
    @available(macOS 15, *)
    public init(recognizer: any DictationRecognizer, speech: any SpeechSource,
                turnSilence: Duration = VoiceConversation.defaultTurnSilence,
                keepsReply: @escaping @Sendable (String) -> Bool = { _ in false },
                echo: EchoHandling = .systemRemoval) {
        self.init(VoiceConversation(recognizer: recognizer, speech: speech, turnSilence: turnSilence, keepsReply: keepsReply, echo: echo),
                  recorders: MacRecorders(), clock: SystemDictationClock())
    }
    #endif

    init(_ conversation: VoiceConversation, recorders: any RecorderWatch, clock: any DictationClock) {
        self.conversation = conversation
        self.recorders = recorders
        self.clock = clock
    }

    /// Returns at once. The first event is `paused` when another app records already. Throws only `.alreadyRunning`.
    public func start() throws -> AsyncStream<ConversationEvent> {
        guard running == nil else { throw ConversationError.alreadyRunning }
        isStopping = false
        stopper = nil
        pausedBy = nil
        failure = nil
        let (stream, output) = AsyncStream.makeStream(of: ConversationEvent.self, bufferingPolicy: .unbounded)
        output.onTermination = { [weak self] reason in
            guard case .cancelled = reason else { return }
            Task { [weak self] in await self?.stop() }
        }
        running = Task { await self.run(output) }
        return stream
    }

    /// Speaks the parts as `VoiceConversation.speak` does. Throws `.anotherAppRecords` in a pause.
    public func speak(_ parts: AsyncStream<String>) async throws {
        try refuseInAPause()
        try await conversation.speak(parts)
    }

    /// Speaks a complete reply, sentence by sentence.
    public func speak(_ text: String) async throws {
        try refuseInAPause()
        try await conversation.speak(text)
    }

    /// Ends the reply at once and listens.
    public func stopReply() async { await conversation.stopReply() }

    /// Closes the microphone and the player at once, in every state, and returns when `ended` has been sent. Words that
    /// were not a whole turn yet come before it as a turn that is not complete, unless another app records.
    public func stop() async {
        guard let running else { return }
        isStopping = true
        sleeper?.cancel()
        if stopper == nil { stopper = Task { [conversation] in _ = await conversation.stop() } }
        await running.value
    }

    /// See `VoiceConversation.waitUntilClosed`.
    public func waitUntilClosed() async { await conversation.waitUntilClosed() }

    /// See `VoiceConversation.sounds`. In a pause nothing comes.
    nonisolated public func sounds() -> AsyncStream<VoiceSound> { conversation.sounds() }

    private func refuseInAPause() throws {
        guard running != nil else { throw ConversationError.notRunning }
        guard pausedBy == nil else { throw ConversationError.anotherAppRecords }
    }

    // MARK: Runs

    private func run(_ output: AsyncStream<ConversationEvent>.Continuation) async {
        var outcome = ConversationOutcome()
        while !isStopping {
            if note(await look(), output) {
                await sleep()
                continue
            }
            if let failure { outcome = ConversationOutcome(error: failure); break }
            if isStopping { break }
            outcome = await talk(output)
            if let failure { outcome = ConversationOutcome(error: failure, releaseError: outcome.releaseError) }
            // A microphone that is not known to be closed is not opened again.
            if failure != nil || outcome.releaseError != nil { break }
            // The pause took the place of an error.
            if isCutting { outcome = ConversationOutcome() }
            if isStopping { break }
            if isCutting {
                // At once, two apps that pause for each other would open and close their microphones in step.
                await sleep()
                continue
            }
            // The start of another recording can take the sound device away before the next look.
            guard outcome.error != nil, note(await look(), output) else { break }
            outcome = ConversationOutcome()
        }
        if let stopper { await stopper.value }
        running = nil
        pausedBy = nil
        output.yield(.ended(outcome))
        output.finish()
    }

    private func look() async -> Result<OtherRecorder?, ConversationError> {
        do { return .success(try await recorders.recorder()) } catch { return .failure(.recordersUnreadable(.init(error))) }
    }

    /// Reports a pause, once for each app, or keeps the failure. True in a pause.
    private func note(_ seen: Result<OtherRecorder?, ConversationError>, _ output: AsyncStream<ConversationEvent>.Continuation) -> Bool {
        switch seen {
        case .success(.none): return false
        case .success(.some(let recorder)):
            if !isStopping, pausedBy != recorder { output.yield(.paused(recorder)) }
            pausedBy = recorder
            return true
        case .failure(let error):
            failure = error
            return false
        }
    }

    private func sleep() async {
        guard !isStopping else { return }
        let wait = Task { [clock] in _ = try? await clock.sleep(for: Self.interval) }
        sleeper = wait
        await wait.value
        sleeper = nil
    }

    /// One run of the conversation, from the microphone's opening to its closing.
    private func talk(_ output: AsyncStream<ConversationEvent>.Continuation) async -> ConversationOutcome {
        isCutting = false
        let events: AsyncStream<ConversationEvent>
        do { events = try await conversation.start() } catch { return ConversationOutcome(error: .wrap(error)) }
        // A stop that came before the start found nothing to end.
        if isStopping { await conversation.stop() }
        let watch = Task { await self.watch(output) }
        let outcome = await pass(events, to: output)
        // It can be about to end the run that is over now, and that must not end the next one.
        watch.cancel()
        await watch.value
        return outcome
    }

    /// Passes the events of one run on, except for those that a pause or a failure makes void.
    private func pass(_ events: AsyncStream<ConversationEvent>,
                      to output: AsyncStream<ConversationEvent>.Continuation) async -> ConversationOutcome {
        for await event in events {
            switch event {
            case .ended(let outcome): return outcome
            case .turn:
                if isCutting { break }
                // Since the last look another recording can have begun, or have taken the sound device away.
                let seen = await look()
                if isCutting { break }
                if case .success(.none) = seen { output.yield(event); break }
                if !isStopping { await cut(seen, output) }
            case .microphone(let isOpen):
                if isOpen, !isCutting { pausedBy = nil }
                output.yield(event)
            case .replyEnded(let reply):
                // In a pause the conversation goes on.
                let isPause = isCutting && pausedBy != nil && reply.end == .conversationEnded
                output.yield(.replyEnded(ReplyOutcome(end: isPause ? .stopped : reply.end, failedParts: reply.failedParts,
                                                      unheard: reply.unheard)))
            default:
                if !isCutting { output.yield(event) }
            }
        }
        return ConversationOutcome(error: .notRunning)
    }

    private func watch(_ output: AsyncStream<ConversationEvent>.Continuation) async {
        while !Task.isCancelled {
            do { try await clock.sleep(for: Self.interval) } catch { return }
            let seen = await look()
            guard !Task.isCancelled, !isStopping, !isCutting else { return }
            if case .success(.none) = seen { continue }
            await cut(seen, output)
            return
        }
    }

    /// Ends the run for what was seen. From the report on, nothing that was heard is passed on.
    private func cut(_ seen: Result<OtherRecorder?, ConversationError>, _ output: AsyncStream<ConversationEvent>.Continuation) async {
        isCutting = true
        _ = note(seen, output)
        await conversation.stop()
    }
}
