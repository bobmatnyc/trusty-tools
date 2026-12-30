import Foundation

/// The two tracks of one recorded meeting, which have one start and one clock.
public struct MeetingTracks: Equatable, Sendable {
    /// The microphone of the user. Nil in a meeting in person, where the microphone holds everybody.
    public let you: URL?
    /// The sound whose speakers are told apart.
    public let others: URL?

    public init(you: URL?, others: URL?) {
        self.you = you
        self.others = others
    }
}

/// Why: in a meeting the microphone holds the user and the sound of the app holds the others, so the track says who
/// the user is, and only the other one needs the speaker step.
/// What: the words of each track, the speakers of the other one, and both in the order of their times.
/// Test: `MeetingTranscriptTests`
extension FileTranscriptModel {
    func transcribe(_ tracks: MeetingTracks, _ id: Int) async throws -> FileTranscript {
        switch await words.availability() {
        case .ready: break
        case .needsDownload, .downloading: throw TranscriptError.notInstalled
        case .unavailable(let reason): throw FileProblem.unsupported(reason)
        }
        try check(id)
        show(.words(0), id)
        let share = tracks.you != nil && tracks.others != nil ? 0.5 : 1
        var mine: [TimedWord] = [], theirs: [TimedWord] = []
        if let you = tracks.you { mine = try await wordsAfterDictation(in: you, id, share: share) }
        if let others = tracks.others { theirs = try await wordsAfterDictation(in: others, id, from: 1 - share, share: share) }
        try check(id)
        let isSpoken = { (word: TimedWord) in !word.text.allSatisfy(\.isWhitespace) }
        guard mine.contains(where: isSpoken) || theirs.contains(where: isSpoken) else { throw FileProblem.noSpeech }
        var segments: [SpeakerSegment]?
        if let others = tracks.others, theirs.contains(where: isSpoken) {
            show(.speakers(0), id)
            do {
                segments = try await speakers.segments(in: others, progress: report(id) { .speakers($0) })
            } catch {
                // The text is still useful; the window says that the labels are missing.
                segments = nil
            }
            try check(id)
        } else {
            segments = []
        }
        return FileTranscript(you: mine, others: theirs, segments: segments)
    }
}
