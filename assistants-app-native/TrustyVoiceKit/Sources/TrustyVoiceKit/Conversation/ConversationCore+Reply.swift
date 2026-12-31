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
        guard let id = reply?.id, reply?.received(samples.count, for: part, at: now) == true else { return }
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
        deliverTurn()
        dropRecognition()
        startGuard()
        replyIsPlaying = true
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
        reply?.played(count)
        advanceReply(at: now)
    }

    func playbackFailed(_ error: any Error, of id: UUID, at now: Duration) {
        guard reply?.id == id else { return }
        endReply(.playbackFailed(.init(error)), listenAt: now)
    }

    func stopReply(at now: Duration) { endReply(.stopped, listenAt: now) }

    func tickReply(at now: Duration) {
        playPending(at: now)
        guard let failure = reply?.expire(at: now) else { return }
        order(.cancelFetch)
        send(.replyPartFailed(failure))
        advanceReply(at: now)
    }

    private func advanceReply(at now: Duration) {
        if let end = reply?.end { endReply(end, listenAt: now); return }
        if let next = reply?.nextFetch(at: now) { order(.fetch(next.id, next.text)) }
    }

    /// Ends the reply, if there is one. `listenAt` opens the microphone for the user again.
    func endReply(_ end: ReplyOutcome.End, listenAt now: Duration? = nil) {
        guard let ended = reply else { return }
        let wasPlaying = replyIsPlaying
        reply = nil
        replyIsPlaying = false
        pendingSpeech = []
        pendingSince = nil
        order(.cancelFetch)
        order(.stopPlayer)
        send(.replyEnded(ReplyOutcome(end: end, failedParts: ended.failedParts)))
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

    func resumeReply() {
        guard case .probing = phase else { return }
        dropRecognition()
        startGuard()
        phase = .speaking
        order(.resumePlayer)
        send(.replyResumed)
    }
}
