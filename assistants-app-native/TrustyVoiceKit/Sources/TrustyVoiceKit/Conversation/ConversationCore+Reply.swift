import Foundation

/// Why: while a reply plays, the microphone serves only to notice the user.
/// What: the reply's parts, its pause and probe on voiced audio, and the return to listening.
/// The microphone listens for turns until the reply plays.
/// Test: `BargeInTests`
extension ConversationCore {
    // MARK: Parts

    /// Returns the reply's id for the calls below.
    func beginReply() throws -> UUID {
        switch phase {
        case .listening, .finishing: break
        case .speaking, .probing: throw ConversationError.replyInProgress
        case .authorizing, .opening, .awaitingAudio, .waiting, .releasing, .ended: throw ConversationError.notRunning
        }
        guard reply == nil else { throw ConversationError.replyInProgress }
        let next = ReplyCore(sampleRate: sampleRate)
        reply = next
        return next.id
    }

    func offer(_ part: String, to id: UUID, at now: Duration) {
        guard reply?.id == id else { return }
        reply?.offer(part)
        advanceReply(at: now)
    }

    func closeReply(_ id: UUID, at now: Duration) {
        guard reply?.id == id else { return }
        reply?.close()
        advanceReply(at: now)
    }

    func speech(_ samples: [Float], for part: UUID, at now: Duration) {
        guard let id = reply?.id, reply?.received(samples, for: part, at: now) == true else { return }
        guard !replyIsPlaying else { order(.play(reply: id, samples)); return }
        pendingSpeech.append(samples)
        playPending(at: now)
    }

    /// Why: a reply that starts over the user's voice would cut the turn off.
    /// What: the reply waits until the user's turn has ended, and a complete turn replaces it. It waits at most
    /// 2 s for a voice that brings no words, and 3 s for words that no longer change, as in steady noise; those
    /// words come as a turn that is not complete.
    private func playPending(at now: Duration) {
        // Only the wake phrase ends the wait.
        guard !isWaiting, let id = reply?.id, !pendingSpeech.isEmpty else { return }
        let since = pendingSince ?? now
        pendingSince = since
        if userIsSpeaking(at: now), hasWords || now - since < BargeIn.limit { return }
        let output = self.output()
        if let problem = output.problem { notHeard(problem, at: now); return }
        deliverTurn()
        dropRecognition()
        startGuard()
        replyIsPlaying = true
        reply?.outputName = output.name
        reply?.plays(from: now)
        phase = .speaking
        send(.speaking)
        for samples in pendingSpeech { order(.play(reply: id, samples)) }
        pendingSpeech = []
    }

    private func startGuard() {
        gate = VoicedGate()
        lead = []
    }

    func speechEnded(_ part: UUID, error: (any Error)?, at now: Duration) {
        if let failure = reply?.fetched(part, error: error) { send(.replyPartFailed(failure)) }
        advanceReply(at: now)
    }

    /// `wasHeard` is false when the player lost the audio.
    func played(_ count: Int, of id: UUID, wasHeard: Bool, at now: Duration) {
        guard reply?.id == id else { return }
        guard wasHeard else { playbackFailed(PlaybackError.audioLost, of: id, at: now); return }
        reply?.played(count, at: now)
        advanceReply(at: now)
    }

    func playbackFailed(_ error: any Error, of id: UUID, at now: Duration) {
        guard reply?.id == id else { return }
        if let reason = lostOutput() { notHeard(reason, at: now) } else { endReply(.playbackFailed(.init(error)), listenAt: now) }
    }

    /// Why: the player only says that its sound is lost, not that the speaker is.
    /// What: the reason when the output of this reply is gone or no longer in use. Nil when it is the same or unknown.
    private func lostOutput() -> UnheardReply? {
        let output = self.output()
        if let problem = output.problem { return problem }
        guard let before = reply?.outputName, let name = output.name, name != before else { return nil }
        return .outputChanged(before)
    }

    func stopReply(at now: Duration) { endReply(.stopped, listenAt: now) }

    func tickReply(at now: Duration) {
        // Asked at each tick, also without a reply, so that the answer is new when one begins.
        let output = self.output()
        playPending(at: now)
        if replyIsPlaying, let problem = output.problem { notHeard(problem, at: now); return }
        if phase == .speaking, reply?.isLost(at: now) == true { notHeard(.notPlayed(output.name), at: now); return }
        guard let failure = reply?.expire(at: now) else { return }
        order(.cancelFetch)
        send(.replyPartFailed(failure))
        advanceReply(at: now)
    }

    private func advanceReply(at now: Duration) {
        if let end = reply?.end {
            let output = self.output()
            let reason = reply?.unheard(on: output.name) ?? (replyIsPlaying ? output.problem : nil)
            if let reason, end == .finished { notHeard(reason, at: now) } else { endReply(end, listenAt: now, unheard: reason.map(named)) }
            return
        }
        if let next = reply?.nextFetch(at: now) { order(.fetch(next.id, next.text)) }
    }

    /// Never as `finished`: the caller must tell the user.
    private func notHeard(_ reason: UnheardReply, at now: Duration) {
        let reason = named(reason)
        endReply(.playbackFailed(.init(reason)), listenAt: now, unheard: reason)
    }

    /// The user must read which speaker this reply lost, not what the system found in its place.
    private func named(_ reason: UnheardReply) -> UnheardReply {
        guard let before = reply?.outputName else { return reason }
        switch reason {
        case .noOutput: return .noOutput(before)
        case .muted(let name?), .volumeZero(let name?), .notPlayed(let name?): return name == before ? reason : .outputChanged(before)
        default: return reason
        }
    }

    /// Ends the reply, if there is one. `listenAt` opens the microphone for the user again.
    func endReply(_ end: ReplyOutcome.End, listenAt now: Duration? = nil, unheard: UnheardReply? = nil) {
        guard let ended = reply else { return }
        let wasPlaying = replyIsPlaying
        reply = nil
        replyIsPlaying = false
        pendingSpeech = []
        pendingSince = nil
        order(.cancelFetch)
        order(.stopPlayer)
        send(.replyEnded(ReplyOutcome(end: end, failedParts: ended.failedParts, unheard: unheard)))
        // Without any audio the microphone was never closed to the user.
        guard wasPlaying, let now else { return }
        if case .probing = phase { listenOn(after: ended.text, at: now) } else { listen(after: ended.text, at: now) }
    }

    // MARK: Interruption by the user

    /// Recognition begins at once, with the sound that raised the alarm: a short "stop" may be over before
    /// the reply has left the room. `bargeIn` keeps what that sound can prove.
    func pauseReply(at now: Duration) {
        guard case .speaking = phase else { return }
        let sounds = lead
        lead = []
        bargeIn = BargeIn(paused: now, latency: latency())
        phase = .probing
        order(.pausePlayer)
        send(.replyPaused)
        beginRequest(at: now)
        guard case .probing = phase else { return }
        for sound in sounds { feedRecognizer(sound.samples, at: sound.at) }
    }

    func resumeReply(at now: Duration) {
        guard case .probing = phase else { return }
        dropRecognition()
        reply?.plays(from: now)
        startGuard()
        phase = .speaking
        order(.resumePlayer)
        send(.replyResumed)
    }
}
