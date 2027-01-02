import Foundation

/// Why: the rolling text needs words with times, but FluidAudio gives times for pieces of words only. Its own
/// `buildWordTimings` ends a word at its full stop, which the model often gives only after the pause.
/// What: joins the pieces to the words of `text`, which stays the only source of the text.
/// Test: `ParakeetWordsTests`
enum ParakeetWords {
    typealias Timed = (text: String, start: Double, end: Double)
    /// The pieces and the text differ, so nobody knows which time belongs to which word.
    struct Mismatch: Error {}

    /// One step of the encoder, in seconds.
    static let step = 0.08
    /// The model gives each piece at most four steps. FluidAudio ends a piece without a length at the next piece, so a
    /// longer one hides a pause.
    private static let longest = 4 * step + 0.001

    /// `pieces` start with a space where a word begins. `length` is that of the sound.
    static func words(of text: String, pieces: [Timed], length: Double) throws -> [Timed] {
        var words: [[Timed]] = [], isNew = true
        for piece in pieces {
            if piece.text.first?.isWhitespace == true { isNew = true }
            let letters = piece.text.trimmingCharacters(in: .whitespaces)
            guard !letters.isEmpty else { continue }
            if isNew { words.append([]) }
            isNew = false
            words[words.count - 1].append((letters, piece.start, piece.end))
        }
        guard words.map({ $0.map(\.text).joined() }) == text.split(whereSeparator: \.isWhitespace).map(String.init) else {
            throw Mismatch()
        }
        var timed: [Timed] = [], before = 0.0
        for word in words {
            var (start, end) = times(of: word)
            // Without a time it stays without one: the rolling loop knows what to do.
            if start.isFinite, end.isFinite {
                start = min(max(start, before), length)
                end = min(max(end, start), length)
                before = start
            } else {
                (start, end) = (.nan, .nan)
            }
            timed.append((word.map(\.text).joined(), start, end))
        }
        return timed
    }

    /// Of the pieces that are spoken, or of all when there is none.
    private static func times(of word: [Timed]) -> (Double, Double) {
        let spoken = word.filter { $0.text.contains { $0.isLetter || $0.isNumber } }
        let pieces = spoken.isEmpty ? word : spoken
        guard let first = pieces.first, let last = pieces.last else { return (.nan, .nan) }
        let isStretched = last.end - last.start > longest
        return (first.start, isStretched ? last.start + step : last.end)
    }
}
