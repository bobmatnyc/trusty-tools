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
    /// Sentence by sentence.
    func speak(_ text: String) async throws
    /// As one part, so as one request to the voice.
    func speakWhole(_ text: String) async throws
    func stopReply() async
    func stop() async -> ConversationOutcome?
}

extension VoiceConversation: ConversationService {
    func speakWhole(_ text: String) async throws {
        let (parts, writer) = AsyncStream.makeStream(of: String.self)
        writer.yield(text)
        writer.finish()
        try await speak(parts)
    }
}

/// Why: only an assistant answers (`AssistantReplies`), and the screens and tests need not know how.
/// What: answers one turn that the user has sent. Its task is cancelled when the app gives up on the answer; a
/// later answer is ignored. `notice` tells the user where the answer comes from, or why none can come.
/// `prepare` runs at each start before the microphone opens; an error there means that it stays closed.
/// `lost` is observable: while it is set nobody can answer, so nothing may listen.
/// Test: `PairingGuideTests`, `AssistantConversationTests`, `VoiceRetryTests`
protocol ReplySource: Sendable {
    var notice: String { get }
    /// Why the link to the assistant is not there.
    var lost: LinkError? { get }
    func prepare() async throws
    func reply(to text: String) async throws -> Reply
}

extension ReplySource {
    var lost: LinkError? { nil }
    func prepare() async throws {}
}

/// The answer of an assistant.
struct Reply: Equatable, Sendable { let text: String }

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

/// Why: an answer that the voice did not speak must not speak by itself later, and the button must say what it does.
/// What: the voice gets the answer once more. The assistant gets nothing.
/// Test: `VoiceRetryTests`
struct Again: Equatable {
    let answer: Message.ID
    /// Some of it was heard.
    var wasHeard = false
    /// The conversation is over, so it starts again first, with the unlock.
    var restarts = false
    var title: String { wasHeard ? "Play from the start" : "Retry" }
}

/// Why: every error, interruption and route change must stay visible until the user has seen it.
/// What: one message. `needsSettings` is true when only the Settings app can solve the problem. `again` is the button for an
/// answer that was not spoken, as long as a tap can still do it.
/// Test: `aDeniedPermissionLeadsToSettings`, `anUnsupportedLanguageIsNamedAsACause`
struct Notice: Identifiable, Equatable {
    let id = UUID()
    let date = Date.now
    let text: String
    let needsSettings: Bool
    var again: Again?

    init(_ text: String, needsSettings: Bool = false, again: Again? = nil) {
        self.text = text
        self.needsSettings = needsSettings
        self.again = again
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
