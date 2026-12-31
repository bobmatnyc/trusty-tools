/// Why: a quit in the middle of the work would lose words that nobody can say again.
/// What: what a quit would end now, and the words of the question. A kept text needs no question: it refuses the quit until it is copied.
/// Test: `QuitTests`
public enum QuitQuestion: Sendable {
    case dictation, meeting

    public var title: String {
        switch self {
        case .dictation: "A dictation is not finished."
        case .meeting: "A meeting is being recorded."
        }
    }

    public var line: String {
        switch self {
        case .dictation: "If you quit now, what you said is lost."
        case .meeting: "If you quit now, the recording ends. What it has so far is kept."
        }
    }

    /// The button that changes nothing.
    public var keep: String { self == .dictation ? "Keep Dictating" : "Keep Recording" }
}

/// Why: a key that is still down after the answer would act in the app that gets the keyboard back, or cancel the recording.
/// What: Esc, Return and Enter change nothing but the question: they keep the work. They count when they come up, and only
/// when they went down while the question was there.
/// Test: `QuitTests`
public struct QuitQuestionKeys: Sendable {
    public enum Step: Sendable { case other, taken, keep }
    private static let keep: Set<UInt16> = [Shortcut.escapeKeyCode, 36, 76]
    private var down: UInt16?

    public init() {}

    public mutating func take(_ key: UInt16, isDown: Bool, isRepeat: Bool) -> Step {
        guard Self.keep.contains(key) else { return .other }
        if isDown {
            if !isRepeat { down = key }
            return .taken
        }
        guard down == key else { return .taken }
        down = nil
        return .keep
    }
}

extension DictationController {
    /// To be asked before `prepareToQuit(confirmed:)`. Nil while a kept text waits that is not copied.
    public var quitQuestion: QuitQuestion? {
        guard !isInsertingHeldText, !hasEarlierText else { return nil }
        switch phase {
        // A copied text refuses no quit, so a meeting beside it is asked about.
        case .held: return isHeldTextCopied && desk.holder == .meeting ? .meeting : nil
        // In `.starting` the user may speak already; in `.preparing` the app says that the microphone is off.
        case .starting, .recording, .transcribing, .inserting: return .dictation
        case .idle, .preparing, .notice: return desk.holder == .meeting ? .meeting : nil
        }
    }
}
