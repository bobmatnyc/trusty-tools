import Foundation
import TrustyVoiceKit

/// The part of `Dictation` that the app uses, so that tests need no microphone.
protocol DictationService: Sendable {
    func start() async throws -> AsyncStream<DictationEvent>
    func stop() async -> DictationOutcome?
}

extension Dictation: DictationService {}

/// The part of `VoiceConversation` that the app uses.
protocol ConversationService: Sendable {
    /// False once the run is over, also before its `ended` arrives.
    var isRunning: Bool { get async }
    /// With a phrase the run first waits for it.
    func start(waitingFor phrase: WakePhrase?) async throws -> AsyncStream<ConversationEvent>
    func speak(_ text: String) async throws
    func stopReply() async
    func stop() async -> ConversationOutcome?
}

extension VoiceConversation: ConversationService {}

/// Why: the answer comes from the app itself or from an assistant (`AssistantReplies`), and the screens need not know.
/// What: answers one turn that the user has sent. Its task is cancelled when the app gives up on the answer; a
/// later answer is ignored. `notice` tells the user where the answer comes from.
/// `prepare` runs at each start before the microphone opens; an error there means that it stays closed.
/// Test: `LocalReplySourceTests`, `AssistantConversationTests`
protocol ReplySource: Sendable {
    var notice: String { get }
    func prepare() async throws
    func reply(to text: String) async throws -> Reply
}

extension ReplySource {
    func prepare() async throws {}
}

/// An answer, and whether only the app itself made it.
struct Reply: Equatable, Sendable {
    let text: String
    var isLocalTest = false
}

/// Why: a card must not claim that a turn was sent when it was not, and a lost link must not use up every turn.
/// What: what an error of a reply source tells about its turn. Any other error counts as sent.
protocol ReplyFailure: Error {
    /// The turn was sent, or may have been.
    var wasSent: Bool { get }
    /// The next turn would fail in the same way, so listening ends.
    var endsListening: Bool { get }
    /// Why this one turn is refused. It is on the card, and listening goes on.
    var refusal: String? { get }
}

/// Repeats the turn. It uses no network, account or key.
struct LocalReplySource: ReplySource {
    let notice = "Local test reply: the app repeats your words. No assistant is connected and nothing is sent anywhere."
    func reply(to text: String) async throws -> Reply { Reply(text: "You said: \(text)", isLocalTest: true) }
}

/// Why: every error, interruption and route change must stay visible until the user has seen it.
/// What: one message. `needsSettings` is true when only the Settings app can solve the problem.
/// Test: `aDeniedPermissionLeadsToSettings`, `anUnsupportedLanguageIsNamedAsACause`
struct Notice: Identifiable, Equatable {
    let id = UUID()
    let date = Date.now
    let text: String
    let needsSettings: Bool

    init(_ text: String, needsSettings: Bool = false) {
        self.text = text
        self.needsSettings = needsSettings
    }

    init(_ error: any Error) {
        let cause: DictationError? = switch error {
        case let error as DictationError: error
        case ConversationError.listening(let error): error
        default: nil
        }
        // The package cannot tell a language that Apple does not support from a short outage.
        let text = cause == .recognizerUnavailable
            ? "Speech recognition is unavailable now, or not possible in the language shown above."
            : error.localizedDescription
        self.init(text,
                  needsSettings: cause == .microphonePermissionDenied || cause == .speechPermissionDenied
                      || (error as? CaptureError) == .microphonePermissionDenied)
    }
}
