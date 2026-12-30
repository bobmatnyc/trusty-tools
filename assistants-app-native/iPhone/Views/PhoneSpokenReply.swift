import Foundation

/// Why: #13694 speaks a reply sentence by sentence while it streams, so splitting must not cut "Dr." or "3.50".
/// What: takes the cumulative reply text and returns each newly complete sentence once; `final` flushes the rest.
/// A boundary is `.!?` (or the CJK forms) followed by whitespace, or a newline; a known abbreviation or a
/// single-letter initial before the period is not a boundary.
/// Test: `testFixtureChunksSpeakEachSentenceOnceInOrder`, `testAbbreviationStaysInItsSentence`.
struct PhoneSpeechPassages {
    static let abbreviations: Set<String> = [
        "dr", "mr", "mrs", "ms", "prof", "st", "jr", "sr", "vs", "etc", "e.g", "i.e", "no", "fig", "inc", "ltd", "mt", "a.m", "p.m",
    ]
    private var consumed = 0

    mutating func take(_ text: String, final: Bool) -> [String] {
        guard consumed <= text.count else { return [] } // Text was replaced; never re-speak.
        let remaining = Array(text.dropFirst(consumed))
        var passages: [String] = []
        var start = 0
        for i in remaining.indices where Self.isBoundary(remaining, at: i) {
            append(remaining[start...i], to: &passages)
            start = i + 1
        }
        if final, start < remaining.count {
            append(remaining[start...], to: &passages)
            start = remaining.count
        }
        consumed += start
        return passages
    }

    private func append(_ part: ArraySlice<Character>, to passages: inout [String]) {
        let text = String(part).trimmingCharacters(in: .whitespacesAndNewlines)
        if !text.isEmpty { passages.append(text) }
    }

    private static func isBoundary(_ text: [Character], at i: Int) -> Bool {
        if text[i] == "\n" { return true }
        guard "。！？".contains(text[i]) || ".!?".contains(text[i]) else { return false }
        guard i + 1 < text.count, text[i + 1].isWhitespace else { return false } // Wait for what follows.
        guard text[i] == "." else { return true }
        var j = i
        while j > 0, !text[j - 1].isWhitespace { j -= 1 }
        let word = String(text[j..<i]).lowercased().trimmingCharacters(in: .punctuationCharacters.subtracting(["."]))
        if abbreviations.contains(word) { return false }
        return !(word.count == 1 && word.first?.isLetter == true) // An initial such as "J."
    }
}

/// Why: #13694 starts speech at the first stable sentence instead of at stream close, and must still
/// speak each reply once, in order, and stop cleanly.
/// What: per turn, splits streamed text into passages and hands them out in order through `next(_:)`.
/// `onStart` runs once, when a turn's first passage exists. `finish` queues the rest and closes the turn;
/// a closed or cancelled turn never speaks again. `cancel` drops passages not yet handed out.
/// Test: `testFirstSentenceIsQueuedBeforeTheReplyEnds`, `testAFinishedReplyIsNeverQueuedTwice`,
/// `testCancelStopsQueuedSentences`.
@MainActor final class PhoneSpokenReply {
    var onStart: (@MainActor (String) -> Void)?
    private(set) var turn: String?
    private(set) var queuedText = ""
    private var splitter = PhoneSpeechPassages()
    private var pending: [String] = []
    private var started = false
    private var closed = false
    private var done: Set<String> = []
    private var waiter: CheckedContinuation<Void, Never>?

    /// Streamed text, only after the server marked the reply as the turn's answer.
    func progress(turn id: String, text: String) { feed(id, text, final: false) }

    /// The completed reply. Returns false when the turn was already queued in full or cancelled.
    @discardableResult func finish(turn id: String, text: String) -> Bool {
        guard !done.contains(id) else { return false }
        feed(id, text, final: true)
        return true
    }

    func cancel() {
        if let turn { done.insert(turn) }
        turn = nil
        pending = []
        closed = true
        wake()
    }

    /// `id` never speaks, also when none of its text has arrived yet (#13703).
    func silence(_ id: String) {
        done.insert(id)
        if turn == id { cancel() }
    }

    /// The next passage for `id`, waiting while the reply streams; nil once the turn is closed or cancelled.
    func next(_ id: String) async -> String? {
        while true {
            guard turn == id else { return nil }
            if !pending.isEmpty { return pending.removeFirst() }
            if closed { return nil }
            await withCheckedContinuation { waiter = $0 }
        }
    }

    /// Whether `next` can still hand out a passage for `id` (#14217).
    func hasMore(_ id: String) -> Bool { turn == id && (!closed || !pending.isEmpty) }

    private func feed(_ id: String, _ text: String, final: Bool) {
        guard !done.contains(id) else { return }
        if turn != id {
            cancel()
            turn = id
            splitter = PhoneSpeechPassages()
            queuedText = ""
            started = false
            closed = false
        }
        let parts = splitter.take(text, final: final)
        pending += parts
        for part in parts { queuedText += (queuedText.isEmpty ? "" : " ") + part }
        if final {
            closed = true
            done.insert(id)
        }
        if !started, !pending.isEmpty {
            started = true
            onStart?(id)
        }
        wake()
    }

    private func wake() {
        waiter?.resume()
        waiter = nil
    }
}
