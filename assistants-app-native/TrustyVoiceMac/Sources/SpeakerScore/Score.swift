import Foundation

/// A turn as the app shows it.
public struct ShownTurn: Equatable, Sendable {
    public let speaker: Int?
    public let start: Double
    public let end: Double
    public let isOverlap: Bool
    public init(speaker: Int?, start: Double, end: Double, isOverlap: Bool) {
        self.speaker = speaker
        self.start = start
        self.end = end
        self.isOverlap = isOverlap
    }
}

/// Why: numbers show whether the labels are good enough. This sets no limit.
/// What: compares the shown turns with the reference.
/// - A reference word has the speaker of the turn that is shown at its middle, or of the nearest one within half a
///   second. The numbers of the app and the people of the reference are matched one to one so that most words are right.
/// - A change is the start of a turn by another person than in the turn before. It is missed when the transcript
///   shows no change of its own within one second.
///
/// Test: `ScoreTests`
public struct Score: Equatable, Sendable {
    public private(set) var speakersFound = 0, speakersReal = 0
    public private(set) var words = 0, wordsRight = 0, wordsWithoutTurn = 0, wordsWithoutSpeaker = 0
    /// The person of the reference for each number that got one.
    public private(set) var mapping: [Int: String] = [:]
    public private(set) var changes = 0, changesMissed = 0, changesShown = 0
    /// Seconds of overlap.
    public private(set) var overlapFound = 0.0, overlapMissed = 0.0, overlapWrong = 0.0
    /// Turns with a right mark, without a mark that they need, and with a wrong one.
    public private(set) var marksRight = 0, marksMissed = 0, marksWrong = 0

    /// Shown changes that belong to no real one: labels that jump.
    public var changesWithoutReal: Int { changesShown - (changes - changesMissed) }

    public static let changeTolerance = 1.0
    static let nearest = 0.5

    public init(shown: [ShownTurn], overlaps: [ClosedRange<Double>], reference: Reference) {
        let people = Array(Set(reference.words.map(\.speaker))).sorted()
        let numbers = Array(Set(shown.compactMap(\.speaker))).sorted()
        (speakersFound, speakersReal, words) = (numbers.count, people.count, reference.words.count)

        var counts = [[Int]](repeating: [Int](repeating: 0, count: people.count), count: numbers.count)
        for word in reference.words {
            guard let turn = Self.turn(at: (word.start + word.end) / 2, in: shown) else { wordsWithoutTurn += 1; continue }
            guard let number = turn.speaker.flatMap(numbers.firstIndex(of:)), let person = people.firstIndex(of: word.speaker) else {
                wordsWithoutSpeaker += 1
                continue
            }
            counts[number][person] += 1
        }
        let best = Self.bestMapping(counts)
        for (number, person) in best.enumerated() {
            guard let person else { continue }
            wordsRight += counts[number][person]
            mapping[numbers[number]] = people[person]
        }

        let real = Self.changes(reference.turns.map { ($0.speaker, $0.start) })
        let ours = Self.changes(shown.compactMap { turn in turn.speaker.map { ("\($0)", turn.start) } })
        (changes, changesShown) = (real.count, ours.count)
        var rest = ours[...]
        for change in real {
            while let first = rest.first, first < change - Self.changeTolerance { rest.removeFirst() }
            if let first = rest.first, first <= change + Self.changeTolerance {
                rest.removeFirst()
            } else {
                changesMissed += 1
            }
        }

        let realOverlap = reference.overlaps, ourOverlap = Spans(overlaps)
        overlapFound = realOverlap.common(with: ourOverlap).seconds
        overlapMissed = realOverlap.seconds - overlapFound
        overlapWrong = ourOverlap.seconds - overlapFound
        for turn in shown {
            let isReal = turn.end > turn.start && realOverlap.common(with: Spans([turn.start...turn.end])).seconds > 0
            switch (isReal, turn.isOverlap) {
            case (true, true): marksRight += 1
            case (true, false): marksMissed += 1
            case (false, true): marksWrong += 1
            case (false, false): break
            }
        }
    }

    public var lines: [String] {
        func share(_ part: Int, _ all: Int) -> String {
            all == 0 ? "none" : "\((100 * Double(part) / Double(all)).formatted(.number.precision(.fractionLength(1)))) %"
        }
        func time(_ seconds: Double) -> String { "\(seconds.formatted(.number.precision(.fractionLength(1)))) s" }
        let pairs = mapping.sorted { $0.key < $1.key }.map { "Speaker \($0.key) = \($0.value)" }.joined(separator: ", ")
        return [
            "SPEAKERS found \(speakersFound), real \(speakersReal); best mapping: \(pairs)",
            "WORDS with the right speaker: \(wordsRight) of \(words), \(share(wordsRight, words))"
                + "; of the \(words - wordsWithoutTurn) words where the transcript has text: \(share(wordsRight, words - wordsWithoutTurn))",
            "WORDS without text at their time: \(wordsWithoutTurn); at \"speaker not known\": \(wordsWithoutSpeaker)",
            "CHANGES real \(changes), missed within 1 s: \(changesMissed), \(share(changesMissed, changes)); shown \(changesShown), without a real one: \(changesWithoutReal)",
            "OVERLAP found \(time(overlapFound)), missed \(time(overlapMissed)), wrongly marked \(time(overlapWrong))",
            "OVERLAP MARKS on turns: right \(marksRight), missing \(marksMissed), wrong \(marksWrong)"
        ]
    }

    private static func turn(at time: Double, in shown: [ShownTurn]) -> ShownTurn? {
        func distance(_ turn: ShownTurn) -> Double { max(turn.start - time, time - turn.end, 0) }
        return shown.min { distance($0) < distance($1) }.flatMap { distance($0) <= nearest ? $0 : nil }
    }

    private static func changes(_ turns: [(speaker: String, start: Double)]) -> [Double] {
        zip(turns, turns.dropFirst()).compactMap { $0.speaker == $1.speaker ? nil : $1.start }
    }

    /// For each row the column that it gets, at most one row for a column, with the highest sum.
    static func bestMapping(_ counts: [[Int]]) -> [Int?] {
        let columns = counts.first?.count ?? 0
        precondition(columns <= 16, "a reference has a few people")
        var best: [Int: (sum: Int, choice: [Int?])] = [0: (0, [])]
        for row in counts {
            var next: [Int: (sum: Int, choice: [Int?])] = [:]
            for (used, old) in best.sorted(by: { $0.key < $1.key }) {
                func offer(_ key: Int, _ sum: Int, _ column: Int?) {
                    if next[key].map({ sum > $0.sum }) ?? true { next[key] = (sum, old.choice + [column]) }
                }
                offer(used, old.sum, nil)
                for column in 0..<columns where used & (1 << column) == 0 && row[column] > 0 {
                    offer(used | (1 << column), old.sum + row[column], column)
                }
            }
            best = next
        }
        return best.sorted { $0.key < $1.key }.max { $0.value.sum < $1.value.sum }?.value.choice ?? []
    }
}
