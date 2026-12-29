import Foundation

/// Why: the user must always see which engine turns the voice into text, and why it is not the model (#14631).
/// What: the one place that chooses the engine of a dictation, and its words for the user and the log.
/// Test: `DictationEngineTests`.
enum DictationEngine: Equatable, Sendable {
    /// The speech model on this Mac, by name.
    case model(String)
    /// Apple's recognition. `reason` says why a built-in model is not used; nil in a build without one.
    case apple(reason: String?)

    static let appleName = "Apple speech recognition"

    @MainActor static func choose(for model: (any SpeechModel)?) -> DictationEngine {
        guard let model else { return .apple(reason: nil) }
        let reason: String? = switch model.state {
        case .ready: nil
        case .unknown: "\(model.name) is still being checked."
        case .notDownloaded: "\(model.name) is not downloaded yet. You can download it in Settings."
        case .downloading(let part): "\(model.name) is still downloading (\(percent(part)))."
        case .released: "\(model.name) is not in memory right now. It loads when you dictate."
        case .preparing: "\(model.name) is still being prepared."
        case .damaged: "\(model.name) is damaged. Download it again in Settings."
        case .failed(let problem, _): "\(model.name) does not work: \(problem)"
        }
        return if let reason { .apple(reason: reason) } else { .model(model.name) }
    }

    static func percent(_ part: Double) -> String { "\(Int(min(1, max(0, part)) * 100)) %" }

    var usesModel: Bool { if case .model = self { true } else { false } }

    private var name: String {
        switch self { case .model(let name): name; case .apple: Self.appleName }
    }

    /// A build without a model keeps the old words: there is only one engine.
    private var shown: Bool { self != .apple(reason: nil) }

    /// Why the model is not used.
    var reason: String? { if case .apple(let reason) = self { reason } else { nil } }

    /// Shown during a dictation: the engine, and why it is not the model.
    var notice: String? {
        if let reason { return "Using \(Self.appleName). \(reason)" }
        return usesModel ? "Dictating with \(name)." : nil
    }

    /// `action` with the engine, for the microphone button.
    func label(_ action: String) -> String { shown ? "\(action) (\(name))" : action }

    /// The settings row.
    var settingsValue: String { name }

    /// Never holds the words.
    var logLine: String { "dictation engine=" + (usesModel ? "model" : "apple") }
}

/// What the composer says about its dictation.
extension DesktopDictation {
    var buttonHelp: String {
        if recognizing { return speechEngine.label("Recognizing… Press to dictate more") }
        return speechEngine.label(listening ? "Finish dictation" : "Dictate into the message box")
    }

    var buttonLabel: String { starting ? speechEngine.label("Starting microphone, press to cancel") : buttonHelp }

    /// The line above the message box: what went wrong, then what goes on now.
    var caption: String? {
        var lines = [issue].compactMap { $0 } + queue.notes
        if queue.late { lines.append(DictationLimits.sendingNote) }
        if listening, let notice = speechEngine.notice { lines.append(notice) }
        if recognizing, !queue.late { lines.append("Recognizing…") }
        return lines.isEmpty ? nil : lines.joined(separator: " ")
    }
}
