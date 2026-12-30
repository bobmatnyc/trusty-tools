/// Why: a quit in the middle of the work would lose words that nobody can say again.
/// What: what a quit would end now, and the words of the question. A kept text needs no question: it refuses the quit.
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

extension DictationController {
    /// To be asked before `prepareToQuit(isConfirmed:)`. Nil while a kept text waits.
    public var quitQuestion: QuitQuestion? {
        guard !isInsertingHeldText, !hasEarlierText else { return nil }
        switch phase {
        case .held: return nil
        case .recording, .transcribing, .inserting: return .dictation
        case .idle, .starting, .preparing, .notice: return desk.holder == .meeting ? .meeting : nil
        }
    }
}
