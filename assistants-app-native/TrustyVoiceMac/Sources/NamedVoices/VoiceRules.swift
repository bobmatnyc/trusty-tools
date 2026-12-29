/// Why: a wrong name is worse than no name, so every doubt ends without a question.
/// What: how two voices are compared, how speech is cut before it becomes numbers, and when the app may ask
/// "Sounds like …?". The way is the one of the measurement in `VoiceMeasure`.
/// Test: `VoiceRulesTests`
public enum VoiceRules {
    /// Careful guess, not a proven error rate. The least similarity (cosine) for a question.
    public static let similarityNeeded: Float = 0.70
    /// Careful guess, not a proven error rate. Another stored person this close to the best one gives no question.
    public static let margin: Float = 0.15
    /// Careful guess, not a proven error rate. Own speech needed to remember a voice and to ask about one.
    public static let speechNeeded = 60.0
    /// Voices of people who did not consent may not be compared by themselves, so voices are compared after a click only.
    public static let looksOnlyAfterClick = true
    /// A shorter piece says little about a voice.
    static let shortestPiece = 1.0
    /// The window of the model.
    static let longestPiece = 10.0

    /// From -1 to 1. Nil when the two lists cannot be compared.
    public static func similarity(_ one: [Float], _ two: [Float]) -> Float? {
        guard one.count == two.count else { return nil }
        var product: Float = 0, first: Float = 0, second: Float = 0
        for index in one.indices {
            product += one[index] * two[index]
            first += one[index] * one[index]
            second += two[index] * two[index]
        }
        let result = product / (first * second).squareRoot()
        return result.isFinite ? result : nil
    }

    /// `speech`: the times in which one speaker speaks and no other one.
    public static func hasEnoughSpeech(_ speech: [ClosedRange<Double>]) -> Bool {
        speech.map(length).filter { $0 >= shortestPiece }.reduce(0, +) >= speechNeeded
    }

    /// The first `speechNeeded` seconds, in pieces of 1 to 10 seconds. `speech` is in order.
    public static func pieces(of speech: [ClosedRange<Double>]) -> [ClosedRange<Double>] {
        var pieces: [ClosedRange<Double>] = [], total = 0.0
        for span in speech {
            var start = span.lowerBound
            while true {
                let size = min(longestPiece, span.upperBound - start, speechNeeded - total)
                if size < shortestPiece { break }
                pieces.append(start...(start + size))
                start += size
                total += size
            }
        }
        return pieces
    }

    /// One list from the lists of the pieces; each counts by its direction and its seconds. Nil without a usable one.
    public static func mean(_ parts: [[Float]], of pieces: [ClosedRange<Double>]) -> [Float]? {
        var sum: [Float] = []
        for (part, piece) in zip(parts, pieces) {
            let square = part.reduce(Float(0)) { $0 + $1 * $1 }
            guard square.isFinite, square > 0 else { continue }
            let weight = Float(length(piece)) / square.squareRoot()
            if sum.isEmpty { sum = [Float](repeating: 0, count: part.count) }
            guard sum.count == part.count else { return nil }
            for index in sum.indices { sum[index] += part[index] * weight }
        }
        return sum.isEmpty ? nil : sum
    }

    /// `scores`: for each speaker the similarity with each stored person. `taken`: names that a speaker has already,
    /// in small letters. Gives the speakers to ask about, each with one name.
    public static func suggestions(for scores: [Int: [String: Float]], taken: Set<String> = []) -> [Int: String] {
        var found: [Int: String] = [:]
        var fitting: [String: Int] = [:]
        for (speaker, people) in scores {
            let ranked = people.sorted { $0.value > $1.value }
            guard let best = ranked.first, best.value >= similarityNeeded else { continue }
            fitting[best.key, default: 0] += 1
            if ranked.count > 1, ranked[1].value >= best.value - margin { continue }
            found[speaker] = best.key
        }
        return found.filter { fitting[$0.value] == 1 && !taken.contains($0.value.lowercased()) }
    }

    private static func length(_ span: ClosedRange<Double>) -> Double { span.upperBound - span.lowerBound }
}
