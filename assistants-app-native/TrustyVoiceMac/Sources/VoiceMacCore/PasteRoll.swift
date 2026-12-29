import Foundation

/// A paste that macOS has accepted. `DictationController.pasteRoll` has it from the key press to the end of the insertion.
public struct PasteRoll: Equatable, Sendable {
    public let began: Date

    public init(began: Date) { self.began = began }
}

/// What the band of the wave shows, in Mini and in Full.
public enum Band: Equatable, Sendable {
    case idle, recording
    case pasting(PasteRoll)
}

/// Why: a paste must look like something else than a recording.
/// What: a few level lines that rise through the band at one speed. Each comes from below, fades in, and is gone before the
/// top. The band is full of lines from the first moment, because a paste is short.
/// Test: `PasteBandTests`
public enum PasteLines {
    public struct Line: Equatable, Sendable {
        /// The same line has the same number in every picture.
        public let id: Int
        /// 0 is the lower edge of the band, 1 the upper one.
        public let height: Double
        public let opacity: Double
    }

    static let count = 4
    /// Seconds from the lower to the upper edge.
    static let rise = 0.8
    private static let spacing = rise / Double(count)

    /// `time`: seconds since the key press.
    public static func lines(at time: Double) -> [Line] {
        let time = time.isFinite ? min(max(time, 0), 1e6) : 0, newest = Int(time / spacing)
        return ((newest - count)...newest).compactMap { (id: Int) -> Line? in
            let height = (time - Double(id) * spacing) / rise
            guard height >= 0, height < 1 else { return nil }
            return Line(id: id, height: height, opacity: opacity(at: height))
        }
    }

    /// For Reduce Motion: they stand still, with room for a word in the middle.
    public static let still = (0..<count).map { (id: Int) -> Line in
        let height = (Double(id) + 0.5) / Double(count)
        return Line(id: id, height: height, opacity: opacity(at: height))
    }

    /// 0 at both edges, so that no line jumps in or out.
    static func opacity(at height: Double) -> Double { smooth(height / 0.2) * smooth((1 - height) / 0.45) }

    private static func smooth(_ value: Double) -> Double {
        let value = min(max(value, 0), 1)
        return value * value * (3 - 2 * value)
    }
}
