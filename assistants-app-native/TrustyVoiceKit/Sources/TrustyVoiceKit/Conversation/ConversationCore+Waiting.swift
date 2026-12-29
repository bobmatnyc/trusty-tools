import Foundation

/// Why: while the conversation waits for its phrase, everything else that is said must be forgotten, also after an hour.
/// What: each request holds one stretch of speech: a pause ends it and its words are dropped. So the phrase counts
/// only at the start of what is said after a pause, and the memory and the age of a request stay bounded. The
/// request that heard the phrase goes on, so the words right after it are not lost.
/// Test: `WakeWaitTests`
extension ConversationCore {
    enum WaitLimit {
        /// This long without a voice ends a stretch of speech.
        static let pause = Duration.milliseconds(700)
        /// Steady noise has no pause. Then this long without a new word ends the stretch.
        static let unchanged = Duration.milliseconds(1_500)
        /// The time for the rest of a phrase that has begun.
        static let restOfPhrase = Duration.seconds(2)
    }

    /// True until the phrase was heard. Nothing that was recognised may leave the core then.
    var isWaiting: Bool {
        switch phase {
        case .waiting: true
        case .awaitingAudio: phrase != nil
        default: false
        }
    }

    func observeWaiting(_ result: RecognitionResult, at now: Duration) {
        guard let phrase else { return }
        feed.noteText()
        let old = transcript.words
        // A result that starts with the phrase holds all that counts.
        if phrase.remainder(of: result.text) != nil { transcript = DictationTranscript() }
        note(result, at: now)
        if transcript.words != old { changedAt = now }
        guard phase == .waiting, !isMidSentence, phrase.remainder(of: transcript.words) != nil else { return }
        isAddressed = true
        isUnconfirmed = true
        confirmPhrase(with: result)
        phase = .listening
        send(.listening)
        if hasWords { send(.text(words)) }
    }

    /// A partial result can still lose the phrase; a final one that holds it settles that it was said.
    func confirmPhrase(with result: RecognitionResult) {
        if isAddressed, result.isFinal, phrase?.remainder(of: result.text) != nil { isUnconfirmed = false }
    }

    /// True when a new spelling shows that the phrase was not said. The words are dropped, a reply that has not
    /// begun to play ends, and the wait goes on.
    func withdrawsPhrase(at now: Duration) -> Bool {
        guard isAddressed, phrase?.remainder(of: transcript.words) == nil else { return false }
        let next = held
        // Played later, it would end the wait without the phrase.
        endReply(.stopped)
        dropRecognition()
        isUnconfirmed = false
        phase = .waiting
        send(.waiting)
        isMidSentence = true
        beginRequest(at: now)
        for sound in next { feedRecognizer(sound.samples, at: sound.at) }
        return true
    }

    /// The recognizer ended the request by itself, perhaps in the middle of a sentence.
    func waitingRequestEnded(at now: Duration) {
        feed.requestEnded()
        waitAfresh(midSentence: hasHeardWords && !isQuiet(at: now), at: now)
    }

    func tickWaiting(at now: Duration) {
        let isStretch = hasHeardWords || isMidSentence
        let unchanged = now - max(changedAt ?? requestBegan, requestBegan)
        let hasEnded = if phrase?.mayBegin(with: transcript.words) == true {
            unchanged >= WaitLimit.restOfPhrase
        } else {
            endsInQuiet(unchanged, at: now) || unchanged >= WaitLimit.unchanged
        }
        let age = now - requestBegan
        if isStretch, hasEnded {
            replaceRequest(midSentence: false, at: now)
        } else if age > DictationCore.Limit.rollover || (age > DictationCore.Limit.quietRollover && isQuiet(at: now)) {
            replaceRequest(midSentence: isStretch, at: now)
        }
    }

    private var hasHeardWords: Bool { !transcript.words.isEmpty }

    private func isQuiet(at now: Duration) -> Bool {
        feed.voiced.map { now - $0 >= WaitLimit.pause } ?? true
    }

    /// A voice too soft to count as one shows only in its words.
    private func endsInQuiet(_ unchanged: Duration, at now: Duration) -> Bool {
        let wasLoud = feed.voiced.map { $0 >= requestBegan } ?? false
        return isQuiet(at: now) && (wasLoud || unchanged >= WaitLimit.pause)
    }

    /// The new request gets the newest sound again: a soft first word may be in it.
    private func replaceRequest(midSentence: Bool, at now: Duration) {
        let kept = recent
        waitAfresh(midSentence: midSentence, at: now)
        guard isWaiting else { return }
        for sound in kept { feed.append(sound.samples, at: sound.at) }
    }

    private func waitAfresh(midSentence: Bool, at now: Duration) {
        transcript = DictationTranscript()
        heardAt = nil
        changedAt = nil
        isMidSentence = midSentence
        beginRequest(at: now)
    }
}
