import Foundation

/// Why: nothing may cover the wave, whatever the state.
/// What: the places on the round face, from its middle, with y downwards. The words and the wave have the upper half, the
/// controls the lower one.
/// Test: `FaceLayoutTests`
public enum FaceLayout {
    public static let words = CGRect(x: -62, y: -127, width: 124, height: 16)
    /// Wider than the face at this height: the wave runs from edge to edge, and only the circle cuts it.
    public static let trace = CGRect(x: -134, y: -98, width: 268, height: 90)
    /// The circle that cuts the wave. Outside it are the red edge of a recording and a small gap.
    public static let traceRadius: CGFloat = 138
    /// The red edge, from the edge of the face inwards.
    public static let recordingEdge: CGFloat = 4
    public static let main = CGRect(x: -30, y: 16, width: 60, height: 60)
    /// The caret that says "Ready to dictate" on the folded face, right of the large button.
    public static let ready = CGRect(x: 45, y: 27, width: 22, height: 22)
    /// The rim of that cue, thinner than the red edge.
    public static let readyEdge: CGFloat = 2.5
    public static let smallCount = 5
    private static let smallSize: Double = 36

    /// From left to right along the lower edge.
    public static func small(_ index: Int) -> CGRect {
        let angle: Double = Double.pi / 180 * (160 - Double(index) * 35)
        let x: Double = cos(angle) * 112, y: Double = sin(angle) * 112
        return CGRect(x: x - smallSize / 2, y: y - smallSize / 2, width: smallSize, height: smallSize)
    }
}
