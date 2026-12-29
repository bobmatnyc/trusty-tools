import Foundation

/// Why: an app shows the state of a dictation from one ordered stream.
/// What: `listening` comes at most once, after audio arrived. `text` holds all words so far, not a
/// difference. `ended` is always the last event, for a normal end and for every failure.
/// Test: `listeningComesOnlyAfterAudio`, `deliversTextAndTheOutcome`,
/// `anOpenMicrophoneIsReportedUntilItIsKnownToBeClosed`
public enum DictationEvent: Sendable, Equatable {
    /// The microphone is open, or closed again. Open comes before the first `listening`, and never for a
    /// permission question alone. Closed comes before `ended`, and only when the microphone is known to be
    /// closed. When closing it fails or takes too long, no closed report comes: the outcome in `ended` has a
    /// `releaseError`, and the microphone may still be open.
    case microphone(isOpen: Bool)
    case listening
    case text(String)
    case ended(DictationOutcome)
}

/// Why: a failure must not cost the user the words already recognised.
/// What: `text` is everything recognised. `error` is nil after a normal stop. `isComplete` is true
/// only when the microphone's tail and the last result both arrived in time. `releaseError` is set
/// when the microphone or the audio session could not be released; the text is unaffected. It also
/// tells once of an earlier run whose failure no outcome has told, for example after a cancelled reader.
/// The package never decides what to do with the text.
/// Test: `aRecognizerErrorCarriesTheWords`, `stopWaitsAtMost1200Milliseconds`,
/// `aReleaseFailureReachesTheOutcome`, `aStartThatFailsLateReportsItsReleaseFailure`,
/// `stopAfterAQuickRestartTellsOfTheEarlierMicrophone`, `anUntoldReleaseFailureIsToldOnce`
public struct DictationOutcome: Sendable, Equatable {
    public let text: String
    public let error: DictationError?
    public let isComplete: Bool
    public let releaseError: DictationError?

    public init(text: String, error: DictationError? = nil,
                isComplete: Bool = true, releaseError: DictationError? = nil) {
        self.text = text
        self.error = error
        self.isComplete = isComplete
        self.releaseError = releaseError
    }
}

/// Why: an app chooses a message or a retry from the cause.
/// What: every way a dictation can fail.
/// Test: `startLimitsEndTheDictation`, `noAudioWithinThreeSecondsIsAnError`, `deniedPermissionsReachTheCaller`
public enum DictationError: Error, Sendable, Equatable {
    /// An error of the system or of an injected component.
    public struct Cause: Sendable, Equatable {
        public let domain: String
        public let code: Int
        public let message: String

        public init(_ error: any Error) {
            let error = error as NSError
            (domain, code, message) = (error.domain, error.code, error.localizedDescription)
        }
    }

    case alreadyRunning
    case microphonePermissionDenied
    case speechPermissionDenied
    /// The permission questions were not answered in time.
    case permissionTimedOut
    /// Speech recognition is not available now, or not for this locale.
    case recognizerUnavailable
    /// The device cannot recognise this locale itself, and Apple's servers are not allowed.
    case onDeviceRecognitionUnavailable
    /// Opening the microphone took too long.
    case microphoneDidNotStart
    /// The microphone opened but delivered no audio.
    case noAudio
    /// Closing the microphone took too long; only in `DictationOutcome.releaseError`.
    case microphoneDidNotStop
    /// The audio ended although nobody stopped it.
    case microphoneStopped
    /// The system took the microphone, for example for a call.
    case interrupted
    case audioDeviceDisconnected
    case capture(CaptureError)
    /// An injected `DictationAudio` failed.
    case audioFailed(Cause)
    case recognitionFailed(Cause)

    /// A failed start carries the failure to release its audio session.
    var releaseFailure: DictationError? {
        guard case .capture(.startFailed(_, sessionRelease: let cause?)) = self else { return nil }
        return .capture(.sessionReleaseFailed(cause))
    }

    static func audio(_ error: any Error) -> DictationError {
        error as? DictationError ?? .audioFailed(Cause(error))
    }

    static func recognition(_ error: any Error) -> DictationError {
        error as? DictationError ?? .recognitionFailed(Cause(error))
    }
}

extension DictationError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .alreadyRunning: "A dictation is already running."
        case .microphonePermissionDenied: "Microphone access is not allowed."
        case .speechPermissionDenied: "Speech recognition is not allowed."
        case .permissionTimedOut: "Dictation needs permission. Start again and answer the question."
        case .recognizerUnavailable: "Speech recognition is unavailable."
        case .onDeviceRecognitionUnavailable:
            "This device cannot recognize speech in this language without sending it to a server."
        case .microphoneDidNotStart: "The microphone did not start."
        case .noAudio: "No sound arrives from the microphone."
        case .microphoneDidNotStop: "The microphone did not close in time."
        case .microphoneStopped: "The microphone stopped."
        case .interrupted: "Dictation was interrupted by other audio."
        case .audioDeviceDisconnected: "The audio device was disconnected."
        case .capture(let error): error.localizedDescription
        case .audioFailed(let cause): "The microphone failed: \(cause.message)"
        case .recognitionFailed(let cause): "Speech recognition failed: \(cause.message)"
        }
    }
}
