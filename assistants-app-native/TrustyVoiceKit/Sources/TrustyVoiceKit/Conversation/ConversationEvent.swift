import Foundation

/// Why: an app shows and drives a voice conversation from one ordered stream.
/// What: `listening` comes each time the microphone opens for the user, also after a reply.
/// `text` holds all words of the current turn so far. `ended` is always the last event.
/// Test: `VoiceConversationTests`, `ConversationCoreTests`, `BargeInTests`,
/// `theConversationReportsAnOpenMicrophoneUntilItIsKnownToBeClosed`
public enum ConversationEvent: Sendable, Equatable {
    /// The microphone is open, or closed again. Open comes before the first `listening` or `waiting`, and never for a
    /// permission question alone. Closed comes before `ended`, and only when the microphone is known to be
    /// closed. When closing it fails or takes too long, no closed report comes: the outcome in `ended` has a
    /// `releaseError`, and the microphone may still be open.
    case microphone(isOpen: Bool)
    /// The microphone is open, and only the wake phrase counts. Nothing else that is heard comes as an event.
    /// `listening` follows once the phrase was heard. After that it comes again only when the recognizer
    /// corrects itself and the phrase was not said; forget the text so far then. A reply that has not played ends before it.
    case waiting
    case listening
    case text(String)
    /// The user's words. The app decides what to do with them.
    case turn(VoiceTurn)
    /// The reply plays. It waits for a turn that the user has begun. Nothing is recognised until the user interrupts or the reply ends.
    case speaking
    /// Somebody may be speaking; the reply waits while the package listens.
    case replyPaused
    /// It was nobody, or an echo of the reply.
    case replyResumed
    /// One part of the reply was not spoken in full. The reply goes on unless `replyEnded` follows.
    case replyPartFailed(SpeechPartFailure)
    case replyEnded(ReplyOutcome)
    /// Recognition failed, and the conversation goes on: while a reply was paused, or for the last words of
    /// a turn. That turn follows and is not complete.
    case recognitionFailed(ConversationError)
    /// Only from `PausingConversation`: another app records, so the microphone is closed and nothing is heard, sent or
    /// spoken. Forget the text so far; no turn follows for it. `listening` ends the pause. It can come again when
    /// yet another app records.
    case paused(OtherRecorder)
    case ended(ConversationOutcome)
}

/// Why: a user who sees "paused" must be able to find out why.
/// What: the app that records now. Without a name the system does not tell one.
/// Test: `RecorderRuleTests`
public struct OtherRecorder: Sendable, Equatable {
    public let name: String?

    public init(name: String?) { self.name = name }
}

/// Why: a turn may be an echo of the reply, or cut short, and only the app knows what that means for sending.
/// What: `mayBeEcho` is true when the timing and loudness allow that the microphone heard the reply. A short
/// word spoken over the reply is marked too: the reply stops, but nothing proves who said the word.
/// `repeatsReply` is true for the first turn after or over a reply when all its words occur together in
/// that reply; an answer such as "Tuesday" can do that too. `isComplete` is false when silence did not end
/// the turn or its last words could not be recognised. It is also false for the first turn after a wake phrase
/// when no final result held the phrase.
/// Test: `aFirstTurnWithoutAFinalResultIsNotComplete`, `aTurnFromTheEndOfTheReplyMayBeEcho`, `aLaterLoudTurnIsNoEcho`, `stopKeepsTheWordsSoFar`
public struct VoiceTurn: Sendable, Equatable {
    public let text: String
    public let mayBeEcho: Bool
    public let repeatsReply: Bool
    public let isComplete: Bool

    public init(text: String, mayBeEcho: Bool = false, repeatsReply: Bool = false, isComplete: Bool = true) {
        self.text = text
        self.mayBeEcho = mayBeEcho
        self.repeatsReply = repeatsReply
        self.isComplete = isComplete
    }
}

/// Why: a caller must learn of every part that the user did not hear.
/// What: the text of the part and why it failed.
/// Test: `aFailedPartDoesNotEndTheReply`
public struct SpeechPartFailure: Sendable, Equatable {
    public enum Reason: Sendable, Equatable {
        /// The source reported a time-out, or sent no audio for 30 seconds.
        case timedOut
        /// The source finished without any audio, or with silence only.
        case noAudio
        case failed(DictationError.Cause)
    }
    public let text: String
    public let reason: Reason

    public init(text: String, reason: Reason) {
        self.text = text
        self.reason = reason
    }
}

/// Why: an app shows the rest of a reply as text when it was not spoken.
/// What: how a reply ended and how many of its parts failed. `unheard` names the reason when the reply, or the rest of it,
/// could not be heard; the end is then `playbackFailed` with the same sentence, or `gaveUp`, and never `finished`.
/// `finished` means that the sound was sent to an output that is not known to be silent. The app can speak the same text
/// again with `speak`; the package keeps and sends nothing.
/// Test: `ReplyCoreTests`, `BargeInTests`, `VoiceOutputTests`
public struct ReplyOutcome: Sendable, Equatable {
    public enum End: Sendable, Equatable {
        /// Everything was played, except for the parts that failed.
        case finished
        /// The user spoke. The words follow as `text` and `turn`.
        case interruptedByUser
        /// The user finished a turn before the reply played. Nothing of it was heard, and the turn follows.
        case replaced
        /// The app called `stopReply()`, another app began to record (see `ConversationEvent.paused`), or the wake phrase was taken back before the reply played.
        case stopped
        /// Too many parts failed. The audio that had arrived was played.
        case gaveUp
        /// The player failed or lost its audio, or nobody could hear it; see `unheard`.
        case playbackFailed(DictationError.Cause)
        /// The conversation ended first.
        case conversationEnded
    }
    public let end: End
    public let failedParts: Int
    public let unheard: UnheardReply?

    public init(end: End, failedParts: Int = 0, unheard: UnheardReply? = nil) {
        self.end = end
        self.failedParts = failedParts
        self.unheard = unheard
    }
}

/// Why: a conversation must not end without its cause.
/// What: `error` is nil after `stop()`. `releaseError` is set when the microphone or the audio session
/// was not released. After any outcome the app can call `start()` again.
/// Test: `anInterruptionEndsEverythingAndAllowsAnotherStart`, `aReleaseFailureIsReported`
public struct ConversationOutcome: Sendable, Equatable {
    public let error: ConversationError?
    public let releaseError: ConversationError?

    public init(error: ConversationError? = nil, releaseError: ConversationError? = nil) {
        self.error = error
        self.releaseError = releaseError
    }
}

/// Why: an app chooses a message or a retry from the cause.
/// What: every way a conversation can refuse a call or fail.
/// Test: `callsWithoutAConversationAreRefused`, `missingEchoCancellationReachesTheCaller`
public enum ConversationError: Error, Sendable, Equatable {
    case alreadyRunning
    case notRunning
    /// A reply is under way. End it with `stopReply()` first.
    case replyInProgress
    /// The system did not enable echo cancellation, so the conversation cannot start. `sessionRelease` is
    /// set when the audio session could not be released afterwards either.
    case voiceProcessingUnavailable(DictationError.Cause, sessionRelease: DictationError? = nil)
    /// Another app records, so nothing is spoken now.
    case anotherAppRecords
    /// The system does not say whether another app records. The conversation ends, because it could listen to a dictation.
    case recordersUnreadable(DictationError.Cause)
    /// Permission, microphone, audio device, interruption or recognition.
    case listening(DictationError)

    /// A failed start carries the failure to release its audio session.
    var releaseFailure: ConversationError? {
        switch self {
        case .voiceProcessingUnavailable(_, let release): release.map { .listening($0) }
        case .listening(let error): error.releaseFailure.map { .listening($0) }
        case .alreadyRunning, .notRunning, .replyInProgress, .anotherAppRecords, .recordersUnreadable: nil
        }
    }

    static func wrap(_ error: any Error) -> ConversationError {
        error as? ConversationError ?? .listening(.audio(error))
    }
}

extension ConversationError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .alreadyRunning: "A conversation is already running."
        case .notRunning: "No conversation is running."
        case .replyInProgress: "A reply is already being spoken."
        case .anotherAppRecords: "The conversation is paused while another app records."
        case .recordersUnreadable: "The conversation ended because macOS does not say whether another app records."
        case .voiceProcessingUnavailable(let cause, _): "Echo cancellation is unavailable: \(cause.message)"
        case .listening(.interrupted): "The conversation was interrupted by other audio."
        case .listening(.permissionTimedOut): "Voice needs permission. Start again and answer the question."
        case .listening(let error): error.localizedDescription
        }
    }
}
