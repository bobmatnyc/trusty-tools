import Foundation

/// Why: glass must be seen as glass, and the words on it must be read on every desktop.
/// What: how much of the desktop comes through the face, 0...1, before the glass of macOS does its own part. A clearer or
/// darker face needs only another `clearness`, which the user can choose in `clearnessRange`. What must be read brings its own soft shadow instead of a dark plate; the
/// tests say when that gets too weak on white.
/// Test: `FaceGlassTests`, `FaceClearnessTests`
public enum FaceGlass {
    /// Until the user chooses another one.
    public static let clearness = 0.8
    /// Above it the wave is too weak on a white desktop; below it the glass is no longer seen as glass.
    public static let clearnessRange = 0.2...0.88
    /// For Increase Contrast.
    public static let clearnessWithMoreContrast = 0.12
    /// The rim of the cue "Ready to dictate", and how much a dark line inside it takes from the face, so that it is seen on white.
    public static let readyRim = SIMD3(0.35, 0.95, 0.85)
    public static let readyShade = 0.55

    /// For each value that was saved or chosen, also a broken one.
    public static func allowed(_ clearness: Double?) -> Double {
        guard let clearness, clearness.isFinite else { return Self.clearness }
        return min(max(clearness, clearnessRange.lowerBound), clearnessRange.upperBound)
    }

    /// How dark the film is, 0...1; nil when the face is solid. The two settings of macOS count more than the user's choice here.
    public static func film(_ clearness: Double, isSolid: Bool, hasMoreContrast: Bool) -> Double? {
        isSolid ? nil : 1 - (hasMoreContrast ? clearnessWithMoreContrast : allowed(clearness))
    }

    /// Why the slider changes nothing now, or nil.
    public static func overrideLine(isSolid: Bool, hasMoreContrast: Bool) -> String? {
        if isSolid { return "Reduce Transparency is on in System Settings, so Mini is solid." }
        return hasMoreContrast ? "Increase Contrast is on in System Settings, so Mini is dark." : nil
    }

    /// All words are white, in each state.
    public static let wordLight = 1.0
    /// Red, green and blue of the sign before "Recording"; a stronger red is too dark for a white desktop.
    public static let recordingSymbol = SIMD3<Double>(1, 0.7, 0.7)
    /// Black under the small numerals of the version.
    public static let versionPlate = 0.55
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

/// Why: Mini is never the active window, and macOS may dim its own glass and buttons there.
/// What: own greys, 0...1, on a solid plate, the same in light and dark mode. A button that does not take clicks yet also has a
/// broken edge and no fill, so that it does not differ by its grey alone.
/// Test: `HeldFaceTests`
public enum HeldColors {
    public struct Look: Equatable, Sendable { public let fill, label, edge: Double }

    public static let word = 1.0
    /// "No Insert", which is no button.
    public static let quiet = 0.8

    public static func plate(hasMoreContrast: Bool) -> Double { hasMoreContrast ? 0 : 0.12 }

    /// Insert is a light disc with dark words.
    public static func button(isMain: Bool, isReady: Bool, hasMoreContrast: Bool) -> Look {
        guard isReady else {
            let grey = hasMoreContrast ? 0.8 : 0.66
            return Look(fill: plate(hasMoreContrast: hasMoreContrast), label: grey, edge: grey)
        }
        if isMain { return hasMoreContrast ? Look(fill: 1, label: 0, edge: 1) : Look(fill: 0.95, label: 0.05, edge: 0.95) }
        return hasMoreContrast ? Look(fill: 0, label: 1, edge: 1) : Look(fill: 0.2, label: 1, edge: 0.6)
    }
}
