import TrustyVoiceKit

/// Why: each turn on the page keeps its number, so a late answer never changes the line of another turn.
/// What: the lines of one conversation with their marks. A number is used once, also after `clear`; an unknown one changes nothing.
/// Test: `LiveConversationTests`
struct LiveLines {
    private(set) var all: [ConversationState.Turn] = []
    private var last = 0

    @discardableResult
    mutating func add(_ speaker: ConversationState.Turn.Speaker, _ text: String, _ mark: ConversationState.Turn.Mark? = nil) -> Int {
        last += 1
        all.append(.init(id: last, speaker: speaker, text: text, mark: mark))
        return last
    }

    mutating func write(_ text: String, to line: Int) {
        if let index = all.firstIndex(where: { $0.id == line }) { all[index].text = text }
    }

    mutating func mark(_ mark: ConversationState.Turn.Mark, of line: Int) {
        if let index = all.firstIndex(where: { $0.id == line }) { all[index].mark = mark }
    }

    /// The first reason stays.
    mutating func markUnlessSet(_ mark: ConversationState.Turn.Mark, of line: Int) {
        if let index = all.firstIndex(where: { $0.id == line }), all[index].mark == nil { all[index].mark = mark }
    }

    mutating func remove(_ line: Int) { all.removeAll { $0.id == line } }
    mutating func clear() { all = [] }
}

/// An answer that the kit speaks. The kit reports the end of each one, in their order.
@MainActor final class LiveVoice {
    let line: Int
    let writer: AsyncStream<String>.Continuation
    var hasBegun = false
    /// Why the last part of it failed.
    var reason: String?

    init(line: Int, writer: AsyncStream<String>.Continuation) {
        self.line = line
        self.writer = writer
    }
}

extension SpeechPartFailure.Reason {
    var sentence: String {
        switch self {
        case .timedOut: "Marin made no sound in time."
        case .noAudio: "Marin made no sound."
        case .failed(let cause): cause.message
        }
    }
}
