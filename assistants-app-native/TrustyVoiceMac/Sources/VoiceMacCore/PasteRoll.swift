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

    /// Not a question of `isPaste`, so the turn goes on unchanged when the paste begins.
    public func lines(at date: Date) -> [PasteLines.Line] {
        PasteLines.lines(at: date.timeIntervalSince(began), endedAt: ended?.timeIntervalSince(began))
    }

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
/// even angles; seen from the front they are closer together, thinner and fainter near both edges of the band, but still well
/// seen there, so that in Full the band looks as high as the wave; in Mini it is lower (`miniHeight`). The far side is not
/// drawn. The whole tube is there at full strength from the first moment, so no picture is empty.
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
    static let count = 9
    /// Seconds for half a turn, from the lower to the upper edge.
    static let rise = 1.2
    private static let spacing = rise / Double(count)
    /// The part of the front half in which a line comes at the lower edge or goes at the upper one: 12 degrees, about one point.
    private static let edge = 1.0 / 15
    /// How long the last lines are seen after the paste. A paste can take only 0.2 seconds, too short to be seen well.
    static let tail = 0.5

    /// `time`: seconds since `PasteRoll.began`. After `end` no line comes any more, and all of them fade.
    public static func lines(at time: Double, endedAt end: Double? = nil) -> [Line] {
        let time = time.isFinite ? min(max(time, 0), 1e6) : 0, newest = Int(time / spacing)
        let rest = end.map { min(max(1 - (time - $0) / tail, 0), 1) } ?? 1
        return ((newest - count)...newest).compactMap { (id: Int) -> Line? in
            // 0...1 over the front half.
            let way = (time - Double(id) * spacing) / rise
            guard way >= 0, way < 1, rest > 0, Double(id) * spacing <= end ?? .infinity else { return nil }
            // 0 at both edges, 1 nearest to the eye.
            let front = sin(.pi * way)
            return Line(id: id, height: (1 - cos(.pi * way)) / 2, opacity: smooth(min(way, 1 - way) / edge) * light(front) * rest,
                        width: 0.6 + 0.6 * front)
        }
    }

    /// For Reduce Motion: lines at even heights from edge to edge, about as close as the turning ones in the middle, which stand still.
    public static let still = (0...6).map { (id: Int) -> Line in
        let height = Double(id) / 6, side = 2 * height - 1
        return Line(id: id, height: height, opacity: light((1 - side * side).squareRoot()), width: 1)
    }

    /// `front`: 0 at both edges, 1 nearest to the eye.
    private static func light(_ front: Double) -> Double { 0.5 + 0.5 * front }

    /// How far the lines run over the left and the right edge of the band. In Mini each line is as wide as the inside of
    /// the ring, whose inner edge cuts it, so it ends at the ring at every height. In Full the edges of the band are those of the window.
    public static func overrun(_ form: StandingWave.Form) -> CGFloat {
        form == .dome ? FaceLayout.linesRadius(hasMoreContrast: false) - FaceLayout.trace.width / 2 : 0
    }

    /// The height of the lines in Mini as a part of the height of the wave, around the same middle. The owner wants them about 30
    /// percent lower there than the wave; in Full they are as high as the wave.
    static let miniHeight = 0.7

    /// The left and the right end of a line in a band of this size, before the ring of Mini cuts it.
    public static func ends(of line: Line, in size: CGSize, _ form: StandingWave.Form) -> (left: CGPoint, right: CGPoint) {
        let height = (2 * line.height - 1) * (form == .dome ? miniHeight : 1)
        let y = StandingWave.point(at: 0.5, height: height, in: size, form).y, overrun = overrun(form)
        return (CGPoint(x: -overrun, y: y), CGPoint(x: size.width + overrun, y: y))
    }

    private static func smooth(_ value: Double) -> Double {
        let value = min(max(value, 0), 1)
        return value * value * (3 - 2 * value)
    }
}
