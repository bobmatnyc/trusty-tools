import Foundation

/// Why: the text of a recorded meeting outlives the window. It is the user's own record, so nothing may look whole that is not.
/// What: the id of its recording, so that no text stands under another one; the turns with their times and speaker numbers, the overlaps, and when each speaker is heard. A name that the user
/// gave is not in it: the app promises that a deleted voice takes its name off the text, and a file that is not open would
/// keep it. What cannot be read back exactly is an error when it is written, and no text when it is read.
/// Test: `SavedTranscriptTests`
private struct SavedTranscript: Codable {
    struct Turn: Codable {
        let speaker: Int?
        let start, end: Double
        let text: String
        let isOverlap: Bool
    }
    static let version = 1
    /// More seconds than any recording has; the window cannot show every number.
    static let maximumSeconds = 1_000_000.0

    let version: Int
    let recording: String
    let turns: [Turn]
    let overlaps: [ClosedRange<Double>]
    let hasSpeakers: Bool
    let speech: [Int: [ClosedRange<Double>]]

    var isSound: Bool {
        let times = 0...Self.maximumSeconds
        guard version == Self.version, !turns.isEmpty else { return false }
        guard turns.allSatisfy({ times.contains($0.start) && times.contains($0.end) && ($0.speaker ?? 0) >= 0 }) else { return false }
        return (overlaps + speech.values.flatMap { $0 }).allSatisfy { times.contains($0.lowerBound) && times.contains($0.upperBound) }
    }
}

extension FileTranscript {
    public struct CannotBeSaved: Error {}

    /// For the file of this recording. The names are left out.
    public func saved(of recording: String) throws -> Data {
        let turns = self.turns.map {
            SavedTranscript.Turn(speaker: $0.speaker, start: $0.start, end: $0.end, text: $0.text, isOverlap: $0.isOverlap)
        }
        let data = try JSONEncoder().encode(SavedTranscript(version: SavedTranscript.version, recording: recording, turns: turns, overlaps: overlaps,
                                                            hasSpeakers: hasSpeakers, speech: speech))
        // Otherwise the user would learn only after the next start that there is no text.
        guard FileTranscript(saved: data, of: recording) != nil else { throw CannotBeSaved() }
        return data
    }

    /// Nil for a damaged file, and for one of another version or another recording.
    public init?(saved data: Data, of recording: String) {
        guard let saved = try? JSONDecoder().decode(SavedTranscript.self, from: data), saved.isSound,
              saved.recording == recording else { return nil }
        let turns = saved.turns.enumerated().map { index, turn in
            SpokenTurn(id: index, speaker: turn.speaker, start: turn.start, end: turn.end, text: turn.text, isOverlap: turn.isOverlap)
        }
        self.init(turns: turns, overlaps: saved.overlaps, hasSpeakers: saved.hasSpeakers, speech: saved.speech)
    }
}
