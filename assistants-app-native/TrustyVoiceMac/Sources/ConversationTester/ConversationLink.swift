import Foundation
import Observation
import TrustyVoiceKit

// #14807: what the conversation needs from the assistant. The view and the model know only this file; the target
// GatewayLink has the real connection. The shape of `AssistantTurn` is `PanelModelTurn` of Trusty Assistants, because
// both move to TrustyVoiceKit later.

/// Why: the rules of a conversation are tried without a gateway.
/// What: one turn of the assistant for the words of one finished turn of the user. The stream gives the whole answer
/// so far each time it grows, as Markdown, and finishes, or throws a `LinkProblem`. Ending the reading (a cancelled
/// task) cancels the turn. The text is posted at most once. A short "yes" and a decline are never posted (#14811).
/// Test: `GatewayTurnTests`
@MainActor public protocol AssistantTurn: AnyObject, Sendable {
    func reply(to text: String) -> AsyncThrowingStream<String, any Error>
    /// True when a running turn can be cancelled, so speech over it ends the stale answer.
    var cancelsRunningTurn: Bool { get }
    /// Returns when no turn is under way at the gateway, also none of another conversation: each one is finished, failed or its cancel is answered.
    func waitUntilIdle() async
    /// The words of the last turn, once, if the assistant certainly does not have them: cancelled before the post, or refused.
    /// Ask after `waitUntilIdle`. After an interruption they belong to the next turn.
    func takeUnsent() -> String?
}

/// Why: the view shows the pairing and the session, and tests play them.
/// What: this app as a paired device. All properties but `canUseTouchID` are observable. Only `pair` and `unlock` ask for Touch ID.
/// Each step clears `problem` or sets it.
/// Test: `GatewayPairingTests`
@MainActor public protocol ConversationLink: AnyObject, Sendable, Observable {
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

    /// #14811: call it once for each conversation, in the state `ready`, before the microphone opens. All turns of the
    /// conversation go through the object that it returns. It asks anew whether the assistant can tell spoken turns from
    /// typed ones, and the answer holds for this object to its end: the turns are marked as spoken, or only the check in
    /// this app holds back a "yes". It sends no turn. Throws a `SpokenTurnRefusal`, or `CancellationError` after a cancel or a lock.
    func openConversation() async throws -> any AssistantTurn

    /// Which turns are never sent, for a page that must know it before.
    var heldWords: HeldWords { get }

    /// #14837: start a conversation with Marin before the microphone opens, and end it before `lock` or `leave`.
    var marin: any MarinService { get }
    /// Marin, in the conversation of `ticket`. One request for each part; a cancelled reading ends it. A failure is a
    /// `LinkProblem` with the reason, or `SpeechSourceError.timedOut`. There is no other voice behind it.
    func voice(in ticket: MarinTicket) -> any SpeechSource
    /// Asks the gateway to open the connection for the next sound. A failure means nothing.
    func warmVoice() async
}

/// Why: #14811: a short "yes" and a decline are not sent, so they must neither end an answer nor be joined to other words.
/// What: the rule of the link, and the sentence for such a turn. The link itself also refuses to send one.
/// Test: `aYesAndADeclineAreHeldAndTheAnswerGoesOn`
public struct HeldWords: Sendable {
    public let problem: LinkProblem
    public let matches: @Sendable (String) -> Bool

    public init(problem: LinkProblem, matches: @escaping @Sendable (String) -> Bool) {
        self.problem = problem
        self.matches = matches
    }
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

    /// Without "Not sent.": that is `turn`, and the page writes it before this text.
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

/// Why: #14811: without a clear answer nobody knows how a spoken "yes" is held back.
/// What: why no conversation can start, with one sentence for each case. An assistant that does not know the mark is no such case.
/// Test: `anUnclearListStartsNothing`, `aFailedCheckIsNamed`, `eachSpokenRefusalHasOneSentence`
public enum SpokenTurnRefusal: LocalizedError, Equatable, Sendable, CaseIterable {
    case unusableAnswer
    case unreachable
    case notPaired
    /// Paired, without a session.
    case notConnected
    case sessionEnded

    public var errorDescription: String? {
        switch self {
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
    /// The same text as on the page.
    public static let access = ConversationTexts.pairingAccess
    public static let revoke = "To end the access, open Paired Devices in Trusty Assistants and choose Revoke. Remove Pairing here deletes only the key of Trusty Voice on this Mac; the pairings of Trusty Assistants and of your iPhone stay."
    public static let compare = "Approve in Paired Devices in Trusty Assistants, only if it shows the same characters."
    public static let noTouchID = ConversationTexts.noTouchID
}
