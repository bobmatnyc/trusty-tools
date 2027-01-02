import Foundation

/// Why: an engine may invent words where nobody speaks, and give times that make no sense.
/// What: the words of one window with their place in the recording. Silence never reaches the engine, and a word that
/// lies in silence only is left out. Quiet sound stays.
/// Test: `RollingEarTests`
struct RollingEar: Sendable {
    let recognizer: any TimedRecognizer
    /// About -50 dB, as in Trusty Voice for the Mac.
    static let silence: Float = 0.003
    private static let piece = 1_600

    /// `start` is the place of the first sample.
    func words(of samples: [Float], from start: Double) async throws -> [RollingWord] {
        let sounds = stride(from: 0, to: samples.count, by: Self.piece).map { first in
            Self.isSound(samples[first..<min(first + Self.piece, samples.count)])
        }
        guard sounds.contains(true) else { return [] }
        let missing = max(recognizer.minimumSamples - samples.count, 0)
        let heard = try await recognizer.words(of: missing == 0 ? samples : samples + [Float](repeating: 0, count: missing))
        let length = Double(samples.count) / Double(RollingRules.rate)
        var words: [RollingWord] = [], first = 0.0, before = 0.0
        for word in heard {
            let text = word.text.trimmingCharacters(in: .whitespacesAndNewlines)
            // Without a real time it stands after the word before it: no word may get lost.
            let hasTimes = word.start.isFinite && word.end.isFinite
            let begin = hasTimes ? min(max(word.start, first), length) : before
            let end = hasTimes ? min(max(word.end, begin), length) : begin
            (first, before) = (begin, end)
            guard !text.isEmpty, !hasTimes || Self.hasSound(sounds, from: begin, to: end) else { continue }
            words.append(RollingWord(text: text, start: start + begin, end: start + end, isTimed: hasTimes))
        }
        return words
    }

    private static func isSound(_ samples: ArraySlice<Float>) -> Bool {
        var sum = 0.0
        for sample in samples { sum += Double(sample) * Double(sample) }
        return (sum / Double(samples.count)).squareRoot() > Double(silence)
    }

    /// The times of an engine are not exact: 0.3 s before and after the word count too.
    private static func hasSound(_ sounds: [Bool], from start: Double, to end: Double) -> Bool {
        let first = min(max(Int((start - 0.3) * 10), 0), sounds.count - 1)
        let last = min(max(Int((end + 0.3) * 10), first), sounds.count - 1)
        return sounds[first...last].contains(true)
    }
}
