import Foundation
import LocalAuthentication

/// Why: the user must know after each failure whether the turn left the device and what to do next.
/// What: every failure of the link to the Mac. No text contains a key, a token or a session.
/// Test: `AssistantLinkTests`, `AssistantTurnTests`
enum LinkError: LocalizedError, Equatable {
    // Pairing and unlocking.
    case notAPairingCode, alreadyPaired, codeRefused, approvalTimedOut, revoked, unreachable, wrongMac
    case service(Int)
    case unlockCancelled, noBiometrics, keyUnusable, storage
    // A turn that was not sent.
    case locked, connecting, unpaired, expired, approval, cancelledBeforeSending
    case notSent(String)
    // A turn that was sent, or may have been.
    case notConfirmed, noAnswer, failed(String), stopped, stoppedTooLate, stopNotConfirmed
    // #14811: a turn that was marked as spoken: the assistant refused it, or its receipt was wrong.
    case spokenRefused, spokenUnmarked(cancelled: Bool)

    var errorDescription: String? {
        switch self {
        case .notAPairingCode: "This is not a pairing code. On your Mac, open Paired Devices in Trusty Assistants and tap Pair device."
        case .alreadyPaired: "This app is already paired. Remove the pairing before you pair again."
        case .codeRefused: "The Mac did not accept this code. A code works for 5 minutes and for one device. Make a new one on your Mac."
        case .approvalTimedOut: "This device was not approved on the Mac in time. Tap Unlock to wait again, or remove the pairing."
        case .revoked: "The Mac no longer accepts this device. Remove the pairing, then pair again with a new code."
        case .unreachable: "Your Mac cannot be reached. Check that it is awake and that both devices are online, then tap Unlock."
        case .wrongMac: "The answer did not come from the paired Mac. If you set up the Mac again, remove the pairing and pair again."
        case .service(let status): "The Mac answered, but its service is not ready (HTTP \(status)). Try again in a moment."
        case .unlockCancelled: "Face ID or Touch ID was cancelled. Try again."
        case .noBiometrics: "Face ID or Touch ID is not available. Set it up, or unlock it, in the Settings app. The pairing needs it."
        case .keyUnusable: "The key of this device cannot be used. If Face ID or Touch ID was changed, remove the pairing and pair again."
        case .storage: "The pairing cannot be read, saved or removed now. Unlock this device and try again."
        case .locked: "Not sent. The connection to your Mac is locked. Tap Unlock, then send again."
        case .expired: "The session with your Mac has ended. Tap Unlock to start a new one."
        case .connecting: "The app is not connected to your Mac yet. Finish that first, then start again."
        case .unpaired: "No Mac is paired, so Conversation does not listen. It needs your assistant on the Mac. Words without an answer stay here as cards."
        case .approval: "This app does not approve or decline actions. Do that in Trusty Assistants or on your Mac. To answer a question, say a full sentence, or write one here and tap Send."
        case .cancelledBeforeSending: "Cancelled. Nothing was sent."
        case .notSent(let reason): "Not sent. \(reason)"
        case .notConfirmed: "Not confirmed: the connection failed while the turn was sent. The assistant may have it. It was not sent again. Look in Trusty Assistants before you repeat it."
        case .noAnswer: "The turn was sent, but no complete answer came back. The assistant may still be working. It was not sent again. Look in Trusty Assistants for the answer."
        case .failed(let reason): "The assistant could not answer: \(reason)"
        case .stopped: "Cancelled. The assistant stopped working on this turn."
        case .stoppedTooLate: "The assistant had finished before the cancel arrived. Its answer is in Trusty Assistants."
        case .stopNotConfirmed: "The Mac did not confirm the cancel. The assistant may still be working on this turn."
        case .spokenRefused: "Trusty Assistants did not accept this spoken turn. Nothing was approved, and the turn was not sent again. Trusty Assistants may need an update or a restart."
        case .spokenUnmarked(cancelled: true): "Trusty Assistants did not confirm this spoken turn correctly, so the turn was cancelled. Trusty Assistants may need an update."
        case .spokenUnmarked(cancelled: false): "Trusty Assistants did not confirm this spoken turn correctly, and it did not confirm the cancel. Look at this turn in Trusty Assistants. Trusty Assistants may need an update."
        }
    }

    /// The error of a step before a turn is sent, such as unlocking.
    init(opening error: any Error) {
        switch error {
        case let error as LinkError: self = error
        case let error as LAError:
            switch error.code {
            case .biometryNotAvailable, .biometryNotEnrolled, .biometryLockout, .passcodeNotSet: self = .noBiometrics
            case .userCancel, .appCancel, .systemCancel, .userFallback, .authenticationFailed: self = .unlockCancelled
            default: self = .keyUnusable
            }
        case is SignInExpiry: self = .expired
        case is ChatError, is DecodingError: self = .storage
        case is URLError: self = .unreachable
        default: self = .keyUnusable
        }
    }
}

extension LinkError: ReplyFailure {
    var wasSent: Bool {
        switch self {
        case .notConfirmed, .noAnswer, .failed, .stopped, .stoppedTooLate, .stopNotConfirmed, .spokenRefused, .spokenUnmarked: true
        default: false
        }
    }

    var endsListening: Bool {
        switch self {
        case .approval, .cancelledBeforeSending, .failed, .stopped, .stoppedTooLate, .stopNotConfirmed: false
        default: true
        }
    }

    var refusal: String? { self == .approval ? localizedDescription : nil }
}
