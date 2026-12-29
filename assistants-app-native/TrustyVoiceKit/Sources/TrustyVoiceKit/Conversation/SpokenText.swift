import Foundation

/// Why: speech can start at the first whole sentence, and a failed part then costs one sentence only.
/// What: takes the whole text of a growing reply again and again and returns each new sentence once.
/// A sentence ends at a line break, at `.`, `!` or `?` before a space, or at their CJK forms. English
/// abbreviations and single initials do not end one. Text that became shorter is never spoken again.
/// Test: `SpokenTextTests`
public struct SpokenText: Sendable {
    private static let abbreviations: Set<String> = [
        "dr", "mr", "mrs", "ms", "prof", "st", "jr", "sr", "vs", "etc", "e.g", "i.e", "no", "fig", "inc", "ltd", "mt", "a.m", "p.m"
    ]
    private var consumed = 0

    public init() {}

    /// `isFinal` also returns the rest of the text.
    public mutating func take(_ text: String, isFinal: Bool) -> [String] {
        let remaining = Array(text.dropFirst(consumed))
        var parts: [String] = []
        var start = 0
        for index in remaining.indices where Self.isEnd(remaining, at: index) {
            parts.append(String(remaining[start...index]))
            start = index + 1
        }
        if isFinal, start < remaining.count {
            parts.append(String(remaining[start...]))
            start = remaining.count
        }
        consumed += start
        return parts.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
    }

    private static func isEnd(_ text: [Character], at index: Int) -> Bool {
        let mark = text[index]
        if mark.isNewline || "。！？".contains(mark) { return true }
        // The character after the mark may still be on its way.
        guard ".!?".contains(mark), index + 1 < text.count, text[index + 1].isWhitespace else { return false }
        guard mark == "." else { return true }
        var first = index
        while first > 0, !text[first - 1].isWhitespace { first -= 1 }
        let word = String(text[first..<index]).lowercased()
            .trimmingCharacters(in: .punctuationCharacters.subtracting(["."]))
        return !abbreviations.contains(word) && !(word.count == 1 && word.first?.isLetter == true)
    }
}
