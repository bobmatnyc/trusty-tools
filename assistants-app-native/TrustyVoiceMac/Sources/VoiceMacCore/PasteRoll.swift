import Foundation

/// The turning lines, from the end of the capture through the writing and the paste. `DictationController.pasteRoll` has them.
public struct PasteRoll: Equatable, Sendable {
    /// Stays the same through all of it, so the lines never start again.
    public let began: Date
    /// macOS has accepted the key press. Before that the app only writes.
    public let isPaste: Bool
    /// The text arrived then. The lines that are in the band still rise out of it; nothing is pasted any more.
    public let ended: Date?

    public init(began: Date, isPaste: Bool = false, ended: Date? = nil) {
        self.began = began
        self.isPaste = isPaste
        self.ended = ended
    }

    /// Right after a recording. The lines have appeared already, so the wave turns into them without an empty picture.
    static func afterCapture(at end: Date) -> PasteRoll { PasteRoll(began: end.addingTimeInterval(-PasteLines.fadeIn)) }

    /// For VoiceOver, in the place of the wave.
    public var label: String { ended != nil ? "Not recording." : isPaste ? "Pasting" : "Writing" }
}

/// What the band of the wave shows, in Mini and in Full.
public enum Band: Equatable, Sendable {
    case idle, recording
    case rolling(PasteRoll)
}

/// Why: writing and pasting must look like something else than a recording.
/// What: level lines on a tube that lies on its side and turns, so that they go up at the front, into the field. They sit at
/// even angles; seen from the front they are closer together, thinner and fainter near both edges of the band. The far side
/// is not drawn. The whole tube is there from the first moment, because a paste is short.
/// Test: `PasteBandTests`, `PasteTubeTests`
public enum PasteLines {
    public struct Line: Equatable, Sendable {
        /// The same line has the same number in every picture.
        public let id: Int
        /// 0 is the lower edge of the band, 1 the upper one.
        public let height: Double
        public let opacity: Double
        /// What the strokes are multiplied with.
        public let width: Double
    }

    /// On the front half; the whole tube has twice as many.
    static let count = 6
    /// Seconds for half a turn, from the lower to the upper edge.
    static let rise = 1.2
    private static let spacing = rise / Double(count)
    /// How long the last lines are seen after the paste. A paste can take only 0.2 seconds, too short to be seen well.
    static let tail = 0.5
    /// Seconds in which the tube appears.
    static let fadeIn = 0.1

    /// `time`: seconds since `PasteRoll.began`. After `end` no line comes any more, and all of them fade.
    public static func lines(at time: Double, endedAt end: Double? = nil) -> [Line] {
        let time = time.isFinite ? min(max(time, 0), 1e6) : 0, newest = Int(time / spacing)
        let rest = end.map { min(max(1 - (time - $0) / tail, 0), 1) } ?? 1
        let strength = rest * smooth(time / fadeIn)
        return ((newest - count)...newest).compactMap { (id: Int) -> Line? in
            // 0...1 over the front half.
            let way = (time - Double(id) * spacing) / rise
            guard way >= 0, way < 1, rest > 0, Double(id) * spacing <= end ?? .infinity else { return nil }
            // 0 at both edges, 1 nearest to the eye.
            let front = sin(.pi * way)
            return Line(id: id, height: (1 - cos(.pi * way)) / 2, opacity: pow(front, 1.5) * strength, width: 0.6 + 0.6 * front)
        }
    }

    /// For Reduce Motion: a few lines at even heights, which stand still.
    public static let still = (0..<4).map { (id: Int) -> Line in
        let height = (Double(id) + 0.5) / 4
        return Line(id: id, height: height, opacity: smooth(height / 0.2) * smooth((1 - height) / 0.45), width: 1)
    }

    /// The left and the right end of a line in a band of this size.
    public static func ends(of line: Line, in size: CGSize, _ form: StandingWave.Form) -> (left: CGPoint, right: CGPoint) {
        // Half the widest stroke of the wave.
        let margin: CGFloat = 4, side = CGFloat(StandingWave.sideMargin(form))
        let y = margin + (size.height - 2 * margin) * CGFloat(1 - line.height)
        return (CGPoint(x: side, y: y), CGPoint(x: size.width - side, y: y))
    }

    private static func smooth(_ value: Double) -> Double {
        let value = min(max(value, 0), 1)
        return value * value * (3 - 2 * value)
    }
}
