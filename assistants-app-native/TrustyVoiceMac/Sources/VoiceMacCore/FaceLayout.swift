import Foundation

/// Why: nothing may cover the wave, whatever the state.
/// What: the places on the round face, from its middle, with y downwards. The words and the wave, or a kept text with its
/// buttons, have the upper half, the controls the lower one.
/// Test: `FaceLayoutTests`, `HeldFaceTests`, `AppVersionTests`
public enum FaceLayout {
    public static let words = CGRect(x: -62, y: -127, width: 124, height: 16)
    /// Wider than the face at this height: the wave runs from edge to edge, and only the circle cuts it.
    public static let trace = CGRect(x: -134, y: -98, width: 268, height: 90)
    /// The circle that cuts the wave. Outside it are the red edge of a recording and a small gap.
    public static let traceRadius: CGFloat = 138
    /// The red edge, from the edge of the face inwards.
    public static let recordingEdge: CGFloat = 4
    /// How wide the ring is, from the edge of the face inwards. `FaceFilm` draws it so.
    public static func ring(isRecording: Bool, isReady: Bool, hasMoreContrast: Bool) -> CGFloat {
        if isRecording { return recordingEdge }
        if isReady { return readyEdge }
        return hasMoreContrast ? 2 : 1
    }

    /// The inner edge of the ring after a recording. The turning lines end there, without a gap; the cue comes only after them.
    public static func linesRadius(hasMoreContrast: Bool) -> CGFloat {
        FacePlace.diameter / 2 - ring(isRecording: false, isReady: false, hasMoreContrast: hasMoreContrast)
    }

    /// The circle that cuts what the band shows.
    public static func radius(of band: Band, hasMoreContrast: Bool) -> CGFloat {
        if case .rolling = band { linesRadius(hasMoreContrast: hasMoreContrast) } else { traceRadius }
    }

    /// A kept text has the place of the wave: the title in `words`, then the reason, the text and the buttons.
    public static let heldReason = CGRect(x: -88, y: -106, width: 176, height: 28)
    public static let heldText = CGRect(x: -115, y: -76, width: 230, height: 32)
    /// The circle of the plate behind them, which ends above the middle of the face.
    public static let heldRadius: CGFloat = 142
    public static let heldEnd: CGFloat = -2
    public static let main = CGRect(x: -30, y: 16, width: 60, height: 60)
    /// The running version, between the edge of the folded face and the large button. It is never hidden: only the dark
    /// line of the ready cue reaches in here, down to 5, and it lies behind the plate.
    public static let version = CGRect(x: -34, y: 3, width: 68, height: 12)
    public static let versionSize: CGFloat = 10, versionPadding: CGFloat = 5
    /// The caret that says "Ready to dictate" on the folded face, right of the large button.
    public static let ready = CGRect(x: 45, y: 27, width: 22, height: 22)
    /// The rim of that cue, thinner than the red edge.
    public static let readyEdge: CGFloat = 2.5
    public static let smallCount = 5
    private static let smallSize: Double = 36

    /// Insert, Copy, Discard, from left to right. High above `main`, so a second click on Stop does not meet Insert.
    public static func heldButton(_ index: Int) -> CGRect {
        CGRect(x: -125 + CGFloat(index) * 86, y: -40, width: 78, height: 32)
    }

    /// `point` is measured from the middle of the face, with y downwards.
    public static func isOnHeldButton(_ point: CGPoint, hasInsert: Bool) -> Bool {
        ((hasInsert ? 0 : 1)..<3).contains { heldButton($0).contains(point) }
    }

    /// From left to right along the lower edge.
    public static func small(_ index: Int) -> CGRect {
        let angle: Double = Double.pi / 180 * (160 - Double(index) * 35)
        let x: Double = cos(angle) * 112, y: Double = sin(angle) * 112
        return CGRect(x: x - smallSize / 2, y: y - smallSize / 2, width: smallSize, height: smallSize)
    }
}
