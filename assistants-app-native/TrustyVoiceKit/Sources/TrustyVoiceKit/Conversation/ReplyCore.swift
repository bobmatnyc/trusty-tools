import Foundation

/// Why: one part that cannot be spoken must not cost the rest of a reply, and a source that is away
/// must not hold the conversation up.
/// What: which part is requested next, what still has to be heard, and when the reply is over. It reads
/// ahead: the next part is requested while earlier audio plays, up to `readAhead` seconds of audio.
/// Test: `ReplyCoreTests`
struct ReplyCore {
    static let readAhead = 60.0
    /// The longest wait for audio from the source.
    static let patience = Duration.seconds(30)
    /// How much longer than its sound a player may take to report the end. It covers the delay of a wireless speaker.
    static let playMargin = Duration.seconds(5)
    /// A sample that is not silence, -80 dB.
    static let audible: Float = 0.0001
    static let failureLimit = 3
    static let timeoutLimit = 2

    private struct Fetch {
        let id: UUID
        let text: String
        /// When it began or last delivered audio.
        var progress: Duration
        var hasSound = false
    }

    let id = UUID()
    let sampleRate: Double
    /// The parts requested so far, to compare heard words with.
    private(set) var text = ""
    private(set) var failedParts = 0
    /// The name of the output on which the reply began to play. The system forgets it when the device is gone.
    var outputName: String?
    private var waiting: [String] = []
    private var isClosed = false
    private var fetch: Fetch?
    private var unplayed = 0
    /// When the player last had something to report or began anew.
    private var playedAt = Duration.zero
    private var hasSound = false
    private var hasUnspeakable = false
    private var failuresInRow = 0
    private var timeoutsInRow = 0

    init(sampleRate: Double) { self.sampleRate = sampleRate }

    private var gaveUp: Bool { failuresInRow >= Self.failureLimit || timeoutsInRow >= Self.timeoutLimit }

    /// Set once nothing is left to request or to play.
    var end: ReplyOutcome.End? {
        guard fetch == nil, unplayed == 0 else { return nil }
        if gaveUp { return .gaveUp }
        return isClosed && waiting.isEmpty ? .finished : nil
    }

    /// Set for a reply without any sound, although it had text.
    func unheard(on name: String?) -> UnheardReply? {
        if hasSound { return nil }
        return failedParts > 0 ? .noSound(name) : hasUnspeakable ? .nothingToSay : nil
    }

    /// Text without a letter or a digit, such as "---", has nothing to speak.
    mutating func offer(_ part: String) {
        guard part.contains(where: { $0.isLetter || $0.isNumber }) else { hasUnspeakable = true; return }
        waiting.append(part)
    }

    /// No more parts follow.
    mutating func close() { isClosed = true }

    /// The part to request now, if any.
    mutating func nextFetch(at now: Duration) -> (id: UUID, text: String)? {
        guard fetch == nil, !gaveUp, !waiting.isEmpty, Double(unplayed) < Self.readAhead * sampleRate else { return nil }
        let next = Fetch(id: UUID(), text: waiting.removeFirst(), progress: now)
        fetch = next
        text += (text.isEmpty ? "" : " ") + next.text
        return (next.id, next.text)
    }

    /// Returns false for audio that nobody waits for any more.
    mutating func received(_ samples: [Float], for id: UUID, at now: Duration) -> Bool {
        guard fetch?.id == id, !samples.isEmpty else { return false }
        fetch?.progress = now
        if samples.contains(where: { abs($0) > Self.audible }) {
            fetch?.hasSound = true
            hasSound = true
        }
        if unplayed == 0 { playedAt = now }
        unplayed += samples.count
        return true
    }

    mutating func played(_ count: Int, at now: Duration) {
        unplayed -= count
        playedAt = now
    }

    /// The player begins, or goes on after a pause.
    mutating func plays(from now: Duration) { playedAt = now }

    /// The player had time for everything that it has and reported nothing. Ask only while it plays.
    func isLost(at now: Duration) -> Bool {
        unplayed > 0 && now - playedAt >= .seconds(Double(unplayed) / sampleRate) + Self.playMargin
    }

    /// The source finished part `id`. Returns the failure, if it was one.
    mutating func fetched(_ id: UUID, error: (any Error)?) -> SpeechPartFailure? {
        guard let done = fetch, done.id == id else { return nil }
        fetch = nil
        let reason: SpeechPartFailure.Reason
        if let error {
            reason = error as? SpeechSourceError == .timedOut ? .timedOut : .failed(.init(error))
        } else if !done.hasSound {
            reason = .noAudio
        } else {
            failuresInRow = 0
            timeoutsInRow = 0
            return nil
        }
        failedParts += 1
        failuresInRow += 1
        if reason == .timedOut { timeoutsInRow += 1 }
        return SpeechPartFailure(text: done.text, reason: reason)
    }

    /// Gives up a request that delivers nothing. The caller must cancel it when this returns a failure.
    mutating func expire(at now: Duration) -> SpeechPartFailure? {
        guard let fetch, now - fetch.progress >= Self.patience else { return nil }
        return fetched(fetch.id, error: SpeechSourceError.timedOut)
    }
}
