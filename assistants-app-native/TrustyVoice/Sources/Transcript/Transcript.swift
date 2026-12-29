import Foundation

/// A piece of recognised text, usually one word, with its times in seconds from the start of the recording.
/// The text keeps its own spaces, because not every language puts spaces between words.
struct TimedWord: Codable, Equatable, Sendable {
    var text: String
    let start: Double
    let end: Double

    /// False for text without any time, which `TimedPiece` puts at 0.
    var hasTime: Bool { end > 0 }
}

/// A time in which one voice speaks. `speaker` is the engine's own name for the voice; the screen never shows it.
struct SpeakerSegment: Equatable, Sendable {
    let speaker: String
    let start: Double
    let end: Double
}

/// Sound that is not in the transcript, because its file is missing or damaged.
struct AudioGap: Codable, Equatable, Sendable {
    let start: Double
    /// Nil when it is not known how much is lost at the end.
    let end: Double?
}

/// The text of one recording, as it is stored and shown.
struct Transcript: Codable, Equatable, Sendable {
    struct Line: Codable, Equatable, Sendable {
        /// From 1, in the order in which the speakers are first heard. Nil when no voice was found for the words.
        let speaker: Int?
        let start: Double
        var end: Double
        var text: String
    }

    let lines: [Line]
    /// False when nothing looked for speakers. Then no line has one.
    let hasSpeakers: Bool
    let gaps: [AudioGap]
    /// The words with their times, as long as their speaker labels are missing, so that these can be added later
    /// without the word step. Nil when the labels are there or nothing can make them.
    var unlabelledWords: [TimedWord]?
}

/// Why: the words and the speakers come from two engines that know nothing of each other.
/// What: gives each word the speaker who talks for the longest part of it. In a tie the current speaker goes on,
/// else the one who started first. A word without a segment gets no speaker; none is guessed. Words of one
/// speaker become one line, until a pause or the length limit. It passes over both lists once.
/// Test: `TranscriptJoinTests`
extension Transcript {
    /// Seconds of silence that start a new line.
    static let pause = 2.0
    /// Seconds after which a new line starts, so that a long speech is not one block of text.
    static let longestLine = 60.0

    /// `segments` is nil when there is no engine for speakers.
    init(words: [TimedWord], segments: [SpeakerSegment]?, gaps: [AudioGap] = []) {
        var rest = (segments ?? []).filter { $0.end > $0.start }.sorted { $0.start < $1.start }[...]
        var active: [SpeakerSegment] = []
        var numbers: [String: Int] = [:]
        var current: String?
        var lines: [Line] = []
        for word in words.sorted(by: { $0.start < $1.start }) {
            while let next = rest.first, next.start <= max(word.start, word.end) {
                active.append(next)
                rest.removeFirst()
            }
            active.removeAll { $0.end <= word.start }
            let speaker = word.hasTime ? Self.speaker(of: word, in: active, current: current) : nil
            let isBlank = word.text.allSatisfy(\.isWhitespace)
            if let speaker, !isBlank, numbers[speaker] == nil { numbers[speaker] = numbers.count + 1 }
            let number = speaker.flatMap { numbers[$0] }
            if let last = lines.last, isBlank || (last.speaker == number && word.start - last.end < Self.pause
                && word.start - last.start < Self.longestLine) {
                lines[lines.count - 1].text += word.text
                if !isBlank { lines[lines.count - 1].end = max(last.end, word.end) }
            } else if !isBlank {
                lines.append(Line(speaker: number, start: word.start, end: word.end, text: word.text))
            }
            if !isBlank { current = speaker }
        }
        self.init(lines: lines.map { line in
            var line = line
            line.text = line.text.trimmingCharacters(in: .whitespacesAndNewlines)
            return line
        }, hasSpeakers: segments != nil, gaps: gaps)
    }

    /// `active` is sorted by start.
    private static func speaker(of word: TimedWord, in active: [SpeakerSegment], current: String?) -> String? {
        var shares: [(speaker: String, seconds: Double)] = []
        for segment in active {
            let seconds = min(word.end, segment.end) - max(word.start, segment.start)
            // A word without a length is at one moment, which a segment holds or not.
            guard seconds > 0 || (word.end <= word.start && segment.start <= word.start) else { continue }
            if let index = shares.firstIndex(where: { $0.speaker == segment.speaker }) {
                shares[index].seconds += seconds
            } else {
                shares.append((segment.speaker, seconds))
            }
        }
        guard let most = shares.map(\.seconds).max() else { return nil }
        // Times are sums of fractions, so equal shares can differ in the last digits.
        let best = shares.filter { most - $0.seconds < 0.001 }
        return (best.first { $0.speaker == current } ?? best.first)?.speaker
    }
}
