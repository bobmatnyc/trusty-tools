import Foundation
import Observation
import os
import TrustyVoiceKit

/// Why: a test on a real iPhone must tell why the audio route changed and why listening ended.
/// What: the newest lines, kept in memory for the screen "Audio log" and written to the system log
/// (category `audio`). Callers pass causes and port types. Never pass words of the user or of a reply. Names of
/// devices, which can name a person, go in `names`: only the screen shows them.
/// Test: `AudioLogTests`
@MainActor @Observable
final class AudioLog {
    struct Entry: Identifiable, Equatable {
        let id: Int
        let date = Date.now
        let text: String
        let names: String?

        var line: String { "\(date.formatted(.dateTime.hour().minute().second())) \(text)" }
    }

    static let limit = 200
    private(set) var entries: [Entry] = []
    @ObservationIgnored private var count = 0
    @ObservationIgnored private let logger = Logger(subsystem: Bundle.main.bundleIdentifier ?? "TrustyVoice", category: "audio")

    /// All lines without the names, the oldest first, to share.
    var text: String { entries.map(\.line).joined(separator: "\n") }

    func note(_ text: String, names: String? = nil) {
        logger.notice("\(text, privacy: .public)")
        count += 1
        entries.append(Entry(id: count, text: text, names: names))
        if entries.count > Self.limit { entries.removeFirst() }
    }

    /// The package's errors by case, with domain and code of the system's error. Of any other error only domain and code.
    /// The system's own text is left out, because nobody knows what it holds.
    static func name(of error: any Error) -> String {
        switch error {
        case is ConversationError, is DictationError, is CaptureError: return describe(error)
        default:
            let error = error as NSError
            return "\(error.domain) \(error.code)"
        }
    }

    /// The case and what it carries. A `Cause` is only its domain and code.
    private static func describe(_ value: Any) -> String {
        switch value {
        case let cause as DictationError.Cause: return "\(cause.domain) \(cause.code)"
        case let cause as CaptureError.Cause: return "\(cause.domain) \(cause.code)"
        default: break
        }
        let mirror = Mirror(reflecting: value)
        switch mirror.displayStyle {
        case .enum:
            // A case without a payload has no text of its own.
            guard let child = mirror.children.first else { return "\(value)" }
            return "\(child.label ?? "unknown")(\(describe(child.value)))"
        case .tuple, .optional:
            return mirror.children.isEmpty ? "none" : mirror.children.map { describe($0.value) }.joined(separator: ", ")
        default:
            return "\(type(of: value))"
        }
    }
}
