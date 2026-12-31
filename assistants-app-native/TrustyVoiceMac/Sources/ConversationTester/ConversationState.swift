/// Why: the view of the conversation and the link to the assistant are written apart from each other.
/// What: everything that the view shows, as one plain value. A conversation model fills it; nothing here knows the network,
/// the Keychain or the microphone. Its words are in `ConversationWords.swift`.
/// Test: `ConversationStateTests`
public struct ConversationState: Equatable, Sendable {
    public enum Phase: Equatable, Sendable {
        /// Paired, without a session. Touch ID opens one.
        case locked
        /// Touch ID, or the way to the gateway.
        case connecting
        /// The gateway no longer accepts this app.
        case revoked
        case needsPairing, off, opening, listening, waiting, speaking, pausedByOtherApp, closing
        /// The conversation is over. One plain sentence says why.
        case error(String)
    }

    /// The steps of pairing, shown only in `.needsPairing`.
    public enum PairingStep: Equatable, Sendable {
        case enterCode
        /// The code is read. The user sees the address and goes on with Touch ID.
        case confirm(address: String)
        /// Trusty Assistants shows the same characters and asks for the approval.
        case approval(fingerprint: String)
    }

    /// One text in the conversation. An answer that grows keeps its `id`.
    public struct Turn: Identifiable, Equatable, Sendable {
        public enum Speaker: Equatable, Sendable { case user, assistant }
        public enum Mark: Equatable, Sendable {
            /// The microphone probably heard the app.
            case ownVoice
            case notSent(reason: String)
            /// Sent, and no whole answer came.
            case noAnswer(reason: String)
            /// The connection failed during the sending.
            case notConfirmed
            /// An answer that the user stopped.
            case stopped
            /// The answer is only written.
            case marinUnavailable(reason: String)
            /// Marin began, but did not come to the end.
            case notSpokenToEnd
        }

        public let id: Int
        public let speaker: Speaker
        public var text: String
        public var mark: Mark?

        public init(id: Int, speaker: Speaker, text: String, mark: Mark? = nil) {
            self.id = id
            self.speaker = speaker
            self.text = text
            self.mark = mark
        }
    }

    /// An estimate, never a bill.
    public struct Cost: Equatable, Sendable {
        public var turns: Int
        public var dollars: Double

        public init(turns: Int, dollars: Double) {
            self.turns = turns
            self.dollars = dollars
        }
    }

    public var phase: Phase
    /// What is true for the microphone, not what the phase would suggest.
    public var isMicrophoneOpen = false
    /// The loudness at the microphone, 0 to 1.
    public var level = 0.0
    /// The words of the turn that is not over yet.
    public var heard = ""
    /// The last turns, the oldest first.
    public var turns: [Turn] = []
    /// One plain sentence beside the phase, or nil.
    public var notice: String?
    /// Nil: there is no figure, and nothing is shown.
    public var cost: Cost?
    /// The estimated price of one turn in US cents, for the lines before Start. Nil: they name no number.
    public var centsPerTurn: ClosedRange<Int>?
    /// The daily limit for the voice Marin in US dollars, for all devices together. Nil: the line names no number.
    public var dailyLimit: Double?
    public var pairing = PairingStep.enterCode
    /// False: no fingerprint is set up, the sensor cannot be reached, or it is locked.
    public var canUseTouchID = true

    /// The page offers to remove the pairing.
    public var isPaired = false
    /// The echo removal of macOS did not start. The user decides how to go on.
    public var offersEchoChoice = false
    /// False: speaking over an answer does not stop it.
    public var canInterrupt = true

    public init(phase: Phase = .off) { self.phase = phase }
}

/// What the user asks for in the view.
public enum ConversationAction: Equatable, Sendable {
    case start, stop
    /// Start again, after the echo removal of macOS did not start.
    case startWithHeadphones, startWithoutInterruption
    /// Touch ID, for a new session.
    case unlock
    case removePairing
    /// The pairing code or link, without spaces at its ends.
    case useCode(String)
    /// The user saw the address. Touch ID comes next.
    case pair
    /// Back to the field for the code, or the end of a step that is under way.
    case cancelPairing
}
