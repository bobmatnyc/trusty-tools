import Foundation

/// Why: the wave shows how loud the sound is and how it sounds, and nothing else.
/// What: one standing wave for one moment. Its size is the mean loudness of the last sound, its form and
/// colour come from the shares of low, middle and high sound: few wide arcs, more arcs, fine ripples.
/// The newest sound is in the middle. The frames are read at the
/// speed of the sound, so when none arrive the wave runs out and lies flat.
/// Test: `StandingWaveTests`
public struct StandingWave: Sendable {
    public enum Form: Sendable {
        /// `dome` has fewer arcs, for the narrow upper half of a circle.
        case line, dome
    }

    /// How far the line stays away from the left and the right edge of its frame. In Full it touches the edges of the window.
    public static func sideMargin(_ form: Form) -> Double { form == .line ? 0 : 4 }

    /// Above and below the wave: half its widest stroke.
    public static let margin: CGFloat = 4

    /// Where the wave and the lines after it are drawn in a frame of this size, so both have the same middle, and in Full the same
    /// height; in Mini the lines are lower (`PasteLines.miniHeight`). `place`: 0...1 from left to right.
    /// `height`: -1 is the lower edge of the area of the wave, 1 the upper one.
    public static func point(at place: Double, height: Double, in size: CGSize, _ form: Form) -> CGPoint {
        let side = CGFloat(sideMargin(form)), width = max(size.width - 2 * side, 0), room = max(size.height / 2 - margin, 0)
        return CGPoint(x: side + width * CGFloat(place), y: size.height / 2 - CGFloat(height) * room)
    }

    /// How far a place, 0...1 from left to right, is from the newest sound, 0...1.
    public static func distance(at place: Double) -> Double { min(abs(2 * place - 1), 1) }

    /// One place of a form: how far it is from the newest sound, 0...1, and the height of the three waves there.
    struct Place { let distance: Double, waves: SIMD3<Double> }

    /// What the colours are multiplied with on a light ground; brighter than this, gold is lost there.
    public static let onLight = 0.66
    /// How strong the white line on top is on a dark ground, at its weakest; without it violet is lost there.
    public static let whiteLine = 0.45

    /// The reserve for a late arrival, and the longest look back, in seconds.
    static let reserve = 0.025, longest = 0.5
    private static let violet = SIMD3<Double>(0.42, 0.18, 0.95), cyan = SIMD3<Double>(0, 0.74, 0.92)
    private static let pink = SIMD3<Double>(1, 0.3, 0.62), gold = SIMD3<Double>(1, 0.72, 0.18)
    private static let quiet = SIMD3<Double>(0.4, 0.55, 0.85)
    private static let line = places(.line), dome = places(.dome)

    private let picture: SoundPicture
    /// Where the reading stands and what it covers, in frames.
    private let end: Double, width: Double, reach: Double
    private let isCalm: Bool

    /// `age`: seconds since the last frames arrived. `isCalm`: for Reduce Motion.
    public init(_ picture: SoundPicture, age: Double, isCalm: Bool) {
        self.picture = picture
        self.isCalm = isCalm
        let age = age.isFinite ? min(max(age, 0), 1000) : 0
        // Calm: drawn once per buffer, so it shows all of it at once.
        let behind = isCalm ? 0 : picture.batch + Self.reserve
        end = Double(picture.frames.count) + (age - behind) / picture.step
        width = (isCalm ? Self.longest : 0.2) / picture.step
        reach = (isCalm ? 0 : 0.25) / picture.step
    }

    /// 0...0.96 at a distance from the newest sound.
    public func loudness(at distance: Double) -> Double { Self.bend(mean(distance).x) }

    /// The shares of low, middle and high sound; their sum is 1, or 0 where there is no sound.
    public func tone(at distance: Double) -> SIMD3<Double> {
        let mean = mean(distance)
        guard mean.x > 1e-9 else { return .zero }
        return SIMD3<Double>(mean.y, mean.z, mean.w) / mean.x
    }

    /// The outer position of the wave at each place, -0.96...0.96. Calculate it once per picture.
    public func heights(_ form: Form) -> [Double] {
        (form == .line ? Self.line : Self.dome).map { (place: Place) -> Double in
            let shares: SIMD3<Double> = tone(at: place.distance) * place.waves
            return shares.sum() * loudness(at: place.distance)
        }
    }

    /// What `heights` are multiplied with. The line itself first, then its fading trail. Calm: the two
    /// outer positions, which never move.
    public func swings(at time: Double) -> [Double] {
        if isCalm { return [1, -1] }
        return (0..<4).map { cos((time.isFinite ? time : 0) * 2 * .pi * 1.2 - Double($0) * 0.55) }
    }

    /// 0...1 after a sudden sound; it fades within about 0.4 seconds. Calm: always 0.
    public var glow: Double {
        guard !isCalm else { return 0 }
        var most = 0.0
        for (index, attack) in picture.attacks.enumerated() where Double(index) <= end {
            most = max(most, attack * exp((Double(index) - end) * picture.step / 0.13))
        }
        return most
    }

    /// Red, green and blue: low is deep violet, middle is cyan, high is pink and, with little else, gold.
    public func color(at distance: Double) -> SIMD3<Double> {
        let tone = tone(at: distance)
        let bright: SIMD3<Double> = Self.pink + (Self.gold - Self.pink) * (tone.z * tone.z)
        var color: SIMD3<Double> = Self.violet * tone.x
        color += Self.cyan * tone.y
        color += bright * tone.z
        // Near silence all sounds go to one quiet blue, so the colour does not jump.
        let share = min(loudness(at: distance) * 8, 1)
        return Self.quiet + (color - Self.quiet) * share
    }

    /// The colours for level lines: cyan in the middle, violet outside.
    public static func levelColor(at distance: Double) -> SIMD3<Double> { cyan + (violet - cyan) * distance }

    /// Steep at first, because a laptop microphone gives normal speech at only about -34 dB: that fills 0.77.
    /// Then ever flatter, so louder is still higher and nothing reaches the edge.
    static func bend(_ loudness: Double) -> Double { 0.96 * (1 - exp(-7 * min(max(loudness, 0), 1))) }

    /// The mean of loudness and of loudness times the shares.
    private func mean(_ distance: Double) -> SIMD4<Double> {
        let last = end - (distance.isFinite ? min(max(distance, 0), 1) : 0) * reach
        return (sum(to: last) - sum(to: last - width)) / width
    }

    /// The sum of the first `position` frames, with a part of the frame in between.
    private func sum(to position: Double) -> SIMD4<Double> {
        let sums = picture.sums, place = min(max(position, 0), Double(sums.count - 1)), index = Int(place)
        guard index + 1 < sums.count else { return sums[index] }
        return sums[index] + (sums[index + 1] - sums[index]) * (place - Double(index))
    }

    /// Made once per form. All three waves have their full height in the middle, so every mix of them reaches it.
    private static func places(_ form: Form) -> [Place] {
        (0...240).map { (index: Int) -> Place in
            let x = Double(index) / 240, half = Double.pi * x
            // Full almost to the ends, like the upper half of a circle.
            let arch = max(sin(half), 0).squareRoot()
            var waves: SIMD3<Double>
            if form == .line {
                waves = SIMD3<Double>(sin(5 * half), sin(9 * half), sin(21 * half))
                waves *= arch
            } else {
                waves = SIMD3<Double>(sin(3 * half), sin(7 * half), sin(19 * half))
                waves *= -arch
            }
            return Place(distance: Self.distance(at: x), waves: waves)
        }
    }
}
