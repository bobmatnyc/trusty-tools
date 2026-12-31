import Foundation
import Observation
import TrustyVoiceKit

// #14807: what the conversation needs from the assistant. The view and the model know only this file; the target
// GatewayLink has the real connection. The shape of `AssistantTurn` is `PanelModelTurn` of Trusty Assistants, because
// both move to TrustyVoiceKit later.

/// Why: the rules of a conversation are tried without a gateway.
/// What: one turn of the assistant for the words of one finished turn of the user. The stream gives the whole answer
/// so far each time it grows, as Markdown, and finishes, or throws a `LinkProblem`. Ending the reading (a cancelled
/// task) cancels the turn. The text is posted at most once, and marked as spoken (#14811).
/// Test: `GatewayTurnTests`
@MainActor public protocol AssistantTurn: AnyObject, Sendable {
    func reply(to text: String) -> AsyncThrowingStream<String, any Error>
    /// True when a running turn can be cancelled, so speech over it ends the stale answer.
    var cancelsRunningTurn: Bool { get }
    /// Returns when no turn is under way at the gateway: each one is finished, failed or its cancel is answered.
    func waitUntilIdle() async
}

/// Why: the view shows the pairing and the session, and tests play them.
/// What: this app as a paired device. All properties but `canUseTouchID` are observable. Only `pair` and `unlock` ask for Touch ID.
/// Each step clears `problem` or sets it.
/// Test: `GatewayPairingTests`
@MainActor public protocol ConversationLink: AssistantTurn, Observable {
    var state: LinkState { get }
    /// Why the last step failed, or what is not certain after a cancelled turn.
    var problem: LinkProblem? { get }
    /// The host of the paired gateway, also while its approval is missing.
    var address: String? { get }
    /// Asked anew at each read and not observable: the lid can close at any time. It shows no prompt.
    var canUseTouchID: Bool { get }

    /// Takes a pasted code or link while `state` is `unpaired` or `offered`. It stores and sends nothing.
    /// The code is a secret for 5 minutes: clear the field after this call, and never log it.
    func read(code: String)
    func dropOffer()
    /// The user confirmed this address, the one in `offered`. Asks for Touch ID, makes the key, waits for the approval in
    /// Trusty Assistants and connects. Returns when `state` is final: `ready`, `locked`, `unpaired` or `revoked`.
    func pair(with address: String) async
    /// A new session for a paired app, with Touch ID. Without `ready` nothing may listen.
    func unlock() async
    /// Ends the session, or a step that is under way. It does not cancel a turn at the assistant.
    func lock()
    /// The end of a conversation: cancels every turn, locks at once, and returns when the cancel is answered, after 3 s at most.
    func leave() async
    /// Removes the key and the address of this app only. The gateway keeps the device until it is revoked there.
    func unpair()

    /// #14811: call it before each start of a conversation, in the state `ready`, and start only when it returns. It asks
    /// anew each time, for the assistant that gets the next turn. Throws a `SpokenTurnRefusal`, or `CancellationError`
    /// after a cancel or a lock.
    func requireSpokenTurns() async throws

    /// Marin. One request for each part; a cancelled reading ends it. A failure is a `LinkProblem` with the reason, or
    /// `SpeechSourceError.timedOut`. There is no other voice behind it.
    var voice: any SpeechSource { get }
    /// Asks the gateway to open the connection for the next sound. A failure means nothing.
    func warmVoice() async
}

public enum LinkState: Equatable, Sendable {
    case unpaired
    /// A code was read. The user must confirm this address first.
    case offered(address: String)
    /// Paired, without a session.
    case locked
    /// Touch ID, or the way to the gateway.
    case opening
    /// Trusty Assistants must show the same characters before the user approves there.
    case approving(characters: String)
    case ready
    /// The gateway no longer accepts this app. Only `unpair` helps.
    case revoked
}

/// Why: a line must not say that a turn was sent when it was not.
/// What: one failure in plain words, without a key, a token or a session.
/// Test: `eachProblemSaysWhatBecameOfTheTurn`
public struct LinkProblem: LocalizedError, Equatable, Sendable {
    public enum Turn: Equatable, Sendable {
        case notSent
        /// The connection failed during the post. It is never sent again.
        case notConfirmed
        case sent
    }

    public let message: String
    public let turn: Turn
    /// The next turn would fail in the same way.
    public let endsListening: Bool

    public init(_ message: String, turn: Turn, endsListening: Bool) {
        self.message = message
        self.turn = turn
        self.endsListening = endsListening
    }

    public var errorDescription: String? { message }
}

/// Why: #14811: a spoken "yes" must never approve an action, so the assistant must know which turns are spoken.
/// What: why no conversation can start, with one sentence for each case. Only a clear yes of Trusty Assistants is none of these.
/// Test: `onlyAClearYesAllowsAConversation`, `aFailedCheckIsNamed`, `eachSpokenRefusalHasOneSentence`
public enum SpokenTurnRefusal: LocalizedError, Equatable, Sendable, CaseIterable {
    /// The assistant answered and does not name the mark.
    case needsUpdate
    /// Nothing was said about the mark: the assistant does not run or did not answer, or Trusty Assistants is older than the question.
    case noAnswer
    case unusableAnswer
    case unreachable
    case notPaired
    /// Paired, without a session.
    case notConnected
    case sessionEnded

    public var errorDescription: String? {
        switch self {
        case .needsUpdate: "Trusty Assistants must be updated first, because your assistant does not report that it can tell spoken turns from typed ones."
        case .noAnswer: "Trusty Assistants did not say whether your assistant can tell spoken turns from typed ones, so check that the assistant is running and that Trusty Assistants is up to date."
        case .unusableAnswer: "Trusty Assistants did not say clearly whether it can tell spoken turns from typed ones, so no conversation can start now."
        case .unreachable: "The gateway of Trusty Assistants cannot be reached, so check the network and Tailscale."
        case .notPaired: "Trusty Voice is not paired with Trusty Assistants, so pair it before you start a conversation."
        case .notConnected: "Trusty Voice is not connected to your assistant, so unlock it first."
        case .sessionEnded: "The session with your assistant has ended, so unlock to start a new one."
        }
    }
}

/// Why: the user must know what a pairing allows before the approval, and how to end it.
/// What: the sentences for the pairing, for the view.
/// Test: `theTextsNameTheAccessAndTheWayBack`
public enum PairingText {
    public static let access = "Pairing makes Trusty Voice a device of its own, like a paired iPhone. A paired device can read and change your conversations in Trusty Assistants, send messages to your assistants, and ask for the Marin voice. Files of a workspace and the knowledge of an assistant need a switch of their own in Paired Devices. Trusty Voice uses this only to start one new conversation with your default assistant, to send your turns, to read and cancel its answers, and to get their sound. Its key stays in the Secure Enclave of this Mac and works only with Touch ID."
    public static let revoke = "To end the access, open Paired Devices in Trusty Assistants and choose Revoke. Remove Pairing here deletes only the key of Trusty Voice on this Mac; the pairings of Trusty Assistants and of your iPhone stay."
    public static let compare = "Approve in Paired Devices in Trusty Assistants, only if it shows the same characters."
    public static let noTouchID = "Touch ID cannot be used on this Mac now, and Trusty Voice pairs and connects with Touch ID only. Open the lid, or set up Touch ID in System Settings, Touch ID & Password. After too many wrong tries, lock this Mac and unlock it with the password. Then try again."
}
