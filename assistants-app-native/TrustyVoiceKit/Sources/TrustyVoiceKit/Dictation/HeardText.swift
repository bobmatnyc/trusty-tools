import Foundation

/// Why: whether a result replaces the one before shows only in its words and audio times.
/// What: one recognition result with the comparisons `DictationTranscript` needs.
/// Test: `DictationWordsTests`
struct HeardText {
    var text = ""
    var span: ClosedRange<Double>?
    /// When the result came, in seconds of its request.
    var reported = 0.0

    var words: [String] {
        text.lowercased().split { !$0.isLetter && !$0.isNumber }.map(String.init)
    }

    /// Nil when either result has no times.
    func begins(before other: HeardText) -> Bool? {
        guard let span, let earlier = other.span else { return nil }
        return span.lowerBound < earlier.upperBound
    }

    /// True for a longer or corrected version of `old`, false for new words after it.
    func replaces(_ old: HeardText, extends: Bool, paused: Bool) -> Bool {
        if let span, let before = old.span {
            let gap = span.lowerBound - before.upperBound
            if gap >= 0.5 { return false }
            if gap >= 0 { return extends }
        }
        // Overlapping times prove nothing after a pause: the clock may have started again at zero.
        return !paused || extends
    }

    private static let numbers = Set("""
        zero oh one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen \
        seventeen eighteen nineteen twenty thirty forty fifty sixty seventy eighty ninety hundred thousand million \
        billion half quarter first second third fourth fifth sixth seventh eighth ninth tenth eleventh twelfth \
        thirteenth fourteenth fifteenth sixteenth seventeenth eighteenth nineteenth twentieth thirtieth
        """.split(whereSeparator: \.isWhitespace).map(String.init))

    /// True for a word that digits can replace; "a" only in "a hundred" and the like.
    private static func isNumber(_ word: String, before next: String?) -> Bool {
        numbers.contains(word) || (word == "a" && ["hundred", "thousand", "million", "billion"].contains(next))
    }

    /// True when this text begins with all words of `old`. In an `old` of three words or more,
    /// one of them may have a new spelling, such as "to" and "two". After two equal words,
    /// digits in place of a number word also count, whatever follows them.
    func extends(_ old: HeardText) -> Bool {
        let before = old.words, after = words
        guard after.count >= before.count else { return false }
        let changed = zip(before, after).filter { $0 != $1 }
        guard let index = before.indices.first(where: { before[$0] != after[$0] }) else { return true }
        let was = before[index], now = after[index]
        // Words such as "twenty" may turn into digits once more words follow.
        if index >= 2, now.contains(where: \.isNumber), Self.isNumber(was, before: before.dropFirst(index + 1).first) { return true }
        // `difference` counts the letters that must go or come.
        return changed.count == 1 && before.count >= 3
            && Double(Array(now).difference(from: Array(was)).count) <= 0.4 * Double(was.count + now.count)
    }
}
