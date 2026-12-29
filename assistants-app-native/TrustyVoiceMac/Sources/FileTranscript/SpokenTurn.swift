import Foundation

/// One turn of the transcript, as the window shows it.
public struct SpokenTurn: Identifiable, Equatable, Sendable {
    public let id: Int
    /// From 1, by first appearance; 0 is the user in a recorded meeting. Nil when no voice was found for the words.
    public let speaker: Int?
    /// Seconds from the start of the file.
    public let start: Double
    public let end: Double
    public let text: String
    /// Two voices speak at once somewhere in this turn.
    public let isOverlap: Bool
    /// What the user typed for this speaker. The app never finds a name itself.
    public fileprivate(set) var name: String?

    public var label: String { name ?? numberedLabel }
    /// The label without a name.
    public var numberedLabel: String { speaker.map { $0 == Self.you ? "You" : "Speaker \($0)" } ?? "Speaker not known" }
    /// The number of the user in a recorded meeting.
    static let you = 0
    public var time: String { clockText(start) }

    /// Without colours, so nothing is lost in a plain text.
    public var copyText: String { "[\(time)] \(label)\(isOverlap ? " (overlap)" : ""): \(text)" }
}

/// Such as 1:02:03.
private func clockText(_ seconds: Double) -> String {
    Duration.seconds(seconds.rounded(.down)).formatted(.time(pattern: .hourMinuteSecond))
}

/// Why: the window, both copies and the check tool say the same about a file.
/// What: the turns of one file, in memory; only those of a recorded meeting are saved (`SavedTranscript`). The turns come
/// from the join rules of the iPhone app; the overlap marks are added here. The score of the model is not used: nothing
/// shows what it is worth. The names are part of the turns, so they end with them and cannot get to the voices of
/// another run.
/// Test: `SpokenTurnTests`, `SpeakerNameTests`
public struct FileTranscript: Equatable, Sendable {
    public private(set) var turns: [SpokenTurn]
    /// Where two voices speak at once, in order, without holes or repetitions.
    public let overlaps: [ClosedRange<Double>]
    /// False when the speaker step failed; the text is complete then.
    public let hasSpeakers: Bool
    public internal(set) var seconds = StepSeconds()
    /// How much sound was there, when the file states more. Nil for a complete file.
    public internal(set) var endsEarlyAt: Double?
    /// In a recorded meeting, for each speaker number: the times of the other track in which only that voice speaks.
    public private(set) var speech: [Int: [ClosedRange<Double>]] = [:]

    /// A text that was saved.
    init(turns: [SpokenTurn], overlaps: [ClosedRange<Double>], hasSpeakers: Bool, speech: [Int: [ClosedRange<Double>]]) {
        self.turns = turns
        self.overlaps = overlaps
        self.hasSpeakers = hasSpeakers
        self.speech = speech
    }

    init(words: [TimedWord], segments: [SpeakerSegment]?) {
        let overlaps = Self.overlaps(of: segments ?? [])
        self.overlaps = overlaps
        hasSpeakers = segments != nil
        turns = Transcript(words: words, segments: segments).lines.enumerated().map { index, line in
            SpokenTurn(id: index, speaker: line.speaker, start: line.start, end: line.end, text: line.text,
                       isOverlap: overlaps.contains { $0.lowerBound < line.end && $0.upperBound > line.start })
        }
    }

    /// A recorded meeting: `you` is the microphone, `others` the other track with its speakers. In a tie of the start
    /// the user is first.
    init(you: [TimedWord], others: [TimedWord], segments: [SpeakerSegment]?) {
        // Every word of the user counts as one voice; without labels, the others count as one voice too.
        let mine = you.map { SpeakerSegment(speaker: "you", start: $0.start, end: $0.end) }
        let theirs = segments ?? others.map { SpeakerSegment(speaker: "others", start: $0.start, end: $0.end) }
        let overlaps = Self.overlaps(of: mine + theirs)
        self.overlaps = overlaps
        hasSpeakers = segments != nil
        let lines: [(speaker: Int?, line: Transcript.Line)] = Transcript(words: you, segments: nil).lines.map { (speaker: Optional(SpokenTurn.you), line: $0) }
            + Transcript(words: others, segments: segments).lines.map { (speaker: $0.speaker, line: $0) }
        turns = lines.enumerated()
            .sorted { ($0.element.line.start, $0.offset) < ($1.element.line.start, $1.offset) }
            .enumerated().map { index, found in
                let line = found.element.line
                return SpokenTurn(id: index, speaker: found.element.speaker, start: line.start, end: line.end, text: line.text,
                                  isOverlap: overlaps.contains { $0.lowerBound < line.end && $0.upperBound > line.start })
            }
        speech = Self.speech(of: turns, segments: segments ?? [])
    }

    /// Every turn of the speaker gets the name. Without a visible character the number comes back.
    mutating func rename(_ speaker: Int, to typed: String) {
        let name = SpeakerName.cleaned(typed)
        for index in turns.indices where turns[index].speaker == speaker { turns[index].name = name }
    }

    /// The turns in which a speaker is heard first.
    public var firstTurns: Set<Int> {
        var seen: Set<Int> = []
        return Set(turns.filter { turn in turn.speaker.map { seen.insert($0).inserted } ?? false }.map(\.id))
    }

    public var hasNames: Bool { turns.contains { $0.name != nil } }

    /// Labels that more than one speaker has, in the order of the turns. Capital letters make no difference.
    public var repeatedLabels: [String] {
        var owner: [String: Int?] = [:]
        var found: [(key: String, label: String)] = []
        for turn in turns {
            let key = turn.label.lowercased()
            if let first = owner[key] {
                if first != turn.speaker, !found.contains(where: { $0.key == key }) { found.append((key, turn.label)) }
            } else {
                owner[key] = .some(turn.speaker)
            }
        }
        return found.map(\.label)
    }

    /// A part must not look like the whole.
    public var earlyEnd: String? {
        endsEarlyAt.map { Self.earlyEnd(at: $0) }
    }

    static func earlyEnd(at seconds: Double) -> String {
        "This file ends earlier than it says. The text covers the first \(clockText(seconds))."
    }

    /// Why the turns have no speakers. Nil when the speaker step worked.
    public var speakerNote: String? {
        if hasSpeakers { return nil }
        // The text of a cut file is not complete.
        return endsEarlyAt == nil ? "The text is complete, but the speakers could not be told apart." : "The speakers could not be told apart."
    }

    public var copyText: String { ([earlyEnd].compactMap(\.self) + turns.map(\.copyText)).joined(separator: "\n") }

    /// Times are sums of fractions, so segments that only touch can differ in the last digits.
    private static let shortest = 0.001

    /// Two segments of one voice are no overlap.
    static func overlaps(of segments: [SpeakerSegment]) -> [ClosedRange<Double>] {
        var active: [SpeakerSegment] = []
        var found: [ClosedRange<Double>] = []
        for segment in segments.sorted(by: { $0.start < $1.start }) {
            active.removeAll { $0.end <= segment.start }
            for other in active where other.speaker != segment.speaker {
                let end = min(other.end, segment.end)
                if end - segment.start > shortest { found.append(segment.start...end) }
            }
            active.append(segment)
        }
        // `found` is sorted by its start.
        return found.reduce(into: []) { all, next in
            if let last = all.last, next.lowerBound <= last.upperBound {
                all[all.count - 1] = last.lowerBound...max(last.upperBound, next.upperBound)
            } else {
                all.append(next)
            }
        }
    }
}

/// How long each step took, for the check tool.
public struct StepSeconds: Equatable, Sendable {
    public internal(set) var reading = 0.0, words = 0.0, speakers = 0.0
}

extension FileTranscript {
    /// The join of words and speakers gives numbers, not the engine's names. A number is the voice that fills most of
    /// its turns, and each voice gets one number at most.
    static func speech(of turns: [SpokenTurn], segments: [SpeakerSegment]) -> [Int: [ClosedRange<Double>]] {
        var shared: [(seconds: Double, number: Int, voice: String)] = []
        let voices = Dictionary(grouping: segments, by: \.speaker)
        for (number, own) in Dictionary(grouping: turns.filter { ($0.speaker ?? 0) > 0 }, by: { $0.speaker ?? 0 }) {
            for (voice, spoken) in voices {
                var seconds = 0.0
                for turn in own {
                    for segment in spoken {
                        let both: Double = min(turn.end, segment.end) - max(turn.start, segment.start)
                        seconds += max(0, both)
                    }
                }
                if seconds > 0 { shared.append((seconds, number, voice)) }
            }
        }
        var found: [Int: [ClosedRange<Double>]] = [:]
        var used: Set<String> = []
        for match in shared.sorted(by: { ($0.seconds, $1.number) > ($1.seconds, $0.number) })
        where found[match.number] == nil && !used.contains(match.voice) {
            used.insert(match.voice)
            let others = segments.filter { $0.speaker != match.voice }.sorted { $0.start < $1.start }
            var alone: [ClosedRange<Double>] = []
            for segment in (voices[match.voice] ?? []).sorted(by: { $0.start < $1.start }) {
                var start = max(segment.start, alone.last?.upperBound ?? 0)
                for other in others where other.end > start && other.start < segment.end {
                    if other.start > start { alone.append(start...other.start) }
                    start = max(start, other.end)
                }
                if start < segment.end { alone.append(start...segment.end) }
            }
            found[match.number] = alone
        }
        return found
    }
}
