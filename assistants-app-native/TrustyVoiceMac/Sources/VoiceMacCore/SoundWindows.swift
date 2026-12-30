/// Why: Whisper takes 30 seconds at once. WhisperKit starts the next window where the last sentence ended, by a
/// time that can be a little late; so it lost the "But" of a sentence that began 0.12 s earlier.
/// What: the edges for a sound over 30 s. Each lies in the middle of a silent pause; when the pause goes on
/// after the 30 s, at the 30 s; when it started before the window and nothing better comes, near its end. No
/// window is longer than 30 s, except where speech has no pause for longer. There WhisperKit cuts by itself.
/// Test: `SoundWindowsTests`, and the clips "-pauses" in scripts/remote-model-test.sh
struct SoundWindows {
    private static let longest = 30 * 16_000
    /// 0.02 s. Pauses between sentences can be 0.2 s, too short for the tenths of `Loudness`.
    private static let piece = 320
    /// Silence before and after an edge, 0.1 s. A stop inside a word is shorter than twice that.
    private static let margin = 1_600

    /// Samples, in order.
    private(set) var edges: [Int] = []
    /// True when more than 30 s have no pause, so that WhisperKit may lose a word.
    private(set) var hasLongStretch = false

    init(_ samples: [Float]) {
        guard samples.count > Self.longest else { return }
        let pauses = Self.pauses(in: samples)
        var start = 0
        while samples.count - start > Self.longest {
            var edge = Self.edge(after: start, pauses)
            if edge == nil {
                hasLongStretch = true
                // The first pause after 30 s without one.
                edge = pauses.lazy.map { ($0.lowerBound + $0.upperBound) / 2 }.first { $0 > start + Self.longest }
            }
            guard let next = edge else { return }
            edges.append(next)
            start = next
        }
    }

    /// The widest pause in the second half of the window, so that Whisper gets long pieces; else the last pause.
    private static func edge(after start: Int, _ pauses: [Range<Int>]) -> Int? {
        let limit = start + longest
        var widest: (edge: Int, margin: Int)?, last: Int?, rest: Int?
        for pause in pauses where pause.upperBound > start && pause.lowerBound < limit {
            let from = max(pause.lowerBound, start)
            let edge = min((from + pause.upperBound) / 2, limit)
            let silence = min(edge - from, pause.upperBound - edge)
            guard silence >= margin else { continue }
            if edge >= start + longest / 2, silence >= widest?.margin ?? 0 { widest = (edge, silence) }
            if pause.lowerBound > start { last = edge } else { rest = pause.upperBound - margin }
        }
        return widest?.edge ?? last ?? rest
    }

    private static func pauses(in samples: [Float]) -> [Range<Int>] {
        var pauses: [Range<Int>] = [], start: Int?
        let levels = Loudness.levels(samples, piece: piece)
        for (index, level) in levels.enumerated() {
            if level <= Loudness.silence {
                start = start ?? index * piece
            } else if let from = start {
                pauses.append(from..<index * piece)
                start = nil
            }
        }
        if let from = start { pauses.append(from..<samples.count) }
        return pauses.filter { $0.count >= 2 * margin }
    }
}
