import Foundation

/// Why: glass must be seen as glass, and the words on it must be read on every desktop.
/// What: how much of the desktop comes through the face, 0...1, before the glass of macOS does its own part. A clearer or
/// darker face needs only another `clearness`. What must be read brings its own soft shadow instead of a dark plate; the
/// tests say when that gets too weak on white.
/// Test: `FaceGlassTests`
public enum FaceGlass {
    public static let clearness = 0.8
    /// For Increase Contrast.
    public static let clearnessWithMoreContrast = 0.12
    /// All words are white, in each state.
    public static let wordLight = 1.0
    /// Red, green and blue of the sign before "Recording"; a stronger red is too dark for a white desktop.
    public static let recordingSymbol = SIMD3<Double>(1, 0.7, 0.7)
    /// White added under a button.
    public static let buttonLight = 0.15
    /// How much of a symbol is left while its button is off; its shadow gets weaker with it.
    public static let disabledSymbol = 0.65

    /// Two black shadows, a close and a soft one, are under words and symbols.
    public static let shadow = 0.8
    public static let shadowRadii: (close: Double, soft: Double) = (1, 3)
    /// What they take from the light at the edge of a letter: there about half of each shadow arrives.
    /// This is calculated, not measured. Thin strokes of small words get less, so `shadow` has a reserve.
    public static let shadowAtTheEdge = 1 - (1 - shadow / 2) * (1 - shadow / 2)

    /// Black lines under the line of the wave, each narrower than the one before, so that no edge is seen.
    public static let waveShadow = 0.25
    public static let waveShadowWidths = [8, 6.5, 5, 3.5]
    /// What all of them take from the light under the line itself.
    public static let waveShadowInTheMiddle = 1 - pow(1 - waveShadow, Double(waveShadowWidths.count))
}
