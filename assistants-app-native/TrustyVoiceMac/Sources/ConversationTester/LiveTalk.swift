import Foundation
import TrustyVoiceKit
import VoiceMacCore

/// Why: the rules of the conversation are tried without a microphone or a voice.
/// What: the calls of `PausingConversation` that `LiveConversation` uses. `.ended` is the last event of `start`. Each `speak`
/// that does not throw gives one `replyEnded`.
/// Test: `FakeLiveTalk` stands in for it in `LiveConversationTests`.
protocol LiveTalk: Sendable {
    func start() async throws -> AsyncStream<ConversationEvent>
    func speak(_ parts: AsyncStream<String>) async throws
    func stopReply() async
    func stop() async
    /// After an end with a `releaseError` the microphone can still be closing. Returns when it is closed.
    func waitUntilClosed() async
    /// Call it before `start`. For the meter only: never keep, log or send it.
    func sounds() -> AsyncStream<VoiceSound>
}

/// Why: a dictation into another app must never reach the assistant.
/// What: the kit's `PausingConversation` with Apple's recognition on this Mac and the given voice. There is no other voice.
/// Test: by hand on a Mac.
final class KitLiveTalk: LiveTalk {
    /// As on the iPhone: no tap corrects a turn that was cut in a pause for thought.
    static let turnSilence = Duration.milliseconds(1_800)
    private let conversation: PausingConversation

    init(locale: Locale, voice: any SpeechSource, echo: EchoHandling, keepsReply: @escaping @Sendable (String) -> Bool) {
        conversation = PausingConversation(recognizer: AppleSpeechRecognizer(locale: locale), speech: voice,
                                           turnSilence: Self.turnSilence, keepsReply: keepsReply, echo: echo)
    }

    func start() async throws -> AsyncStream<ConversationEvent> { try await conversation.start() }
    func speak(_ parts: AsyncStream<String>) async throws { try await conversation.speak(parts) }
    func stopReply() async { await conversation.stopReply() }
    func stop() async { await conversation.stop() }
    func waitUntilClosed() async { await conversation.waitUntilClosed() }
    func sounds() -> AsyncStream<VoiceSound> { conversation.sounds() }
}

/// Why: the assistant writes Markdown, and neither the voice nor the page should have its signs.
/// What: the words without the signs for headings, lists, quotes, code, links and emphasis. Line breaks stay.
/// Test: `theSignsOfMarkdownAreNotSpoken`
enum PlainAnswer {
    static func of(_ markdown: String) -> String {
        markdown.split(separator: "\n", omittingEmptySubsequences: false).map { line(String($0)) }.joined(separator: "\n")
            .trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private static func line(_ line: String) -> String {
        if line.trimmingCharacters(in: .whitespaces).hasPrefix("```") { return "" }
        let text = line.replacing(/^\s*(?:#{1,6}|>|[-*+])\s+/, with: "")
        let options = AttributedString.MarkdownParsingOptions(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        guard let plain = try? AttributedString(markdown: text, options: options) else { return text }
        return String(plain.characters)
    }
}

extension ConversationState {
    /// The loudness of a piece of sound in steps of one bar, so that the page is not drawn for each piece.
    static func level(of samples: [Float]) -> Double {
        guard !samples.isEmpty else { return 0 }
        let power = samples.reduce(0) { $0 + Double($1) * Double($1) } / Double(samples.count)
        guard power > 0 else { return 0 }
        // From -50 dB, a quiet room, to -10 dB.
        let share = min(max((10 * log10(power) + 50) / 40, 0), 1)
        return (share * Double(meterBars)).rounded() / Double(meterBars)
    }
}

extension TesterEnd {
    /// Why the conversation ended, for the page.
    var sentence: String? {
        switch self {
        case .shortcut: "The dictation shortcut ended the conversation. Press it again to dictate."
        case .fullClosed, .fullAway: "The conversation ended because this window was closed or out of sight."
        case .asleep: "The conversation ended because the Mac slept or was locked."
        case .quit: nil
        }
    }
}

extension ConversationError {
    /// A Mac whose microphone and speaker do not fit together can also stay silent in place of an error.
    var canMeanNoEchoRemoval: Bool {
        switch self {
        case .voiceProcessingUnavailable, .listening(.noAudio), .listening(.microphoneDidNotStart): true
        default: false
        }
    }

    var sentence: String {
        switch self {
        case .listening(.microphonePermissionDenied): "Trusty Voice may not use the microphone. Allow it in System Settings, Privacy & Security."
        case .listening(.speechPermissionDenied): "Trusty Voice may not use speech recognition. Allow it in System Settings, Privacy & Security."
        case .listening(.onDeviceRecognitionUnavailable), .listening(.recognizerUnavailable):
            "This Mac cannot recognize the language by itself now. Switch on Dictation in System Settings, Keyboard, and try again."
        default: "The conversation ended. \(localizedDescription)"
        }
    }
}
