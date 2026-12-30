import Foundation
import Testing
@testable import VoiceMacCore

@Suite struct StandingWaveTests {
    private let places = (0...240).map { Double($0) / 240 }

    private func picture(_ level: Float, low: Float = 0, mid: Float = 1, high: Float = 0) -> SoundPicture {
        let frame = SoundFrame(level: level, low: low, mid: mid, high: high)
        return SoundPicture([SoundFrame](repeating: frame, count: 60), newest: 4)
    }

    private func size(_ picture: SoundPicture, age: Double = 0.05, isCalm: Bool = false) -> Double {
        let wave = StandingWave(picture, age: age, isCalm: isCalm)
        return (wave.heights(.line) + wave.heights(.dome)).map { abs($0) }.max() ?? 0
    }

    @Test(arguments: [false, true]) func silenceIsFlat(isCalm: Bool) {
        #expect(size(SoundPicture(), isCalm: isCalm) == 0)
        #expect(size(picture(0), isCalm: isCalm) == 0)
        // Room noise.
        #expect(size(picture(0.1), isCalm: isCalm) == 0)
        #expect(picture(0.1).isSilent)
        #expect(!picture(0.5).isSilent)
    }

    @Test(arguments: [false, true]) func eachStepInLoudnessIsLarger(isCalm: Bool) {
        let sizes = [Float(0.1), 0.3, 0.5, 0.7].map { size(picture($0), isCalm: isCalm) }
        for (quiet, loud) in zip(sizes, sizes.dropFirst()) { #expect(loud > quiet + 0.03) }
    }

    @Test func louderIsAlwaysHigherAndNothingReachesTheEdge() {
        var before = -1.0
        for step in 0...100 {
            let height = StandingWave.bend(Double(step) / 100)
            #expect(height > before && height < 0.96)
            before = height
        }
        #expect(size(picture(1)) < 0.96)
    }

    @Test(arguments: [false, true]) func extremeAndInvalidValuesStayInside(isCalm: Bool) {
        let values: [Float] = [.nan, .infinity, -.infinity, .greatestFiniteMagnitude, -5, 1000, 1]
        let bad = values.map { SoundFrame(level: $0, low: $0, mid: -$0, high: $0, attack: $0, seconds: Double($0)) }
        let loud = [SoundFrame](repeating: SoundFrame(level: 1000, low: 1000, mid: 1000, high: 1000, attack: 1000), count: 500)
        for age in [0, -1, 0.1, 1e300, .nan, .infinity] {
            for picture in [SoundPicture(bad, newest: 100), SoundPicture(loud, newest: 9), SoundPicture(bad + loud, newest: -3)] {
                #expect(picture.frames.count <= SoundPicture.limit)
                #expect((0.5...100).contains(picture.restAge))
                let wave = StandingWave(picture, age: age, isCalm: isCalm)
                #expect((0...1).contains(wave.glow))
                #expect(wave.swings(at: age).allSatisfy { (-1...1).contains($0) })
                #expect((wave.heights(.line) + wave.heights(.dome)).allSatisfy { abs($0) < 0.96 })
                for distance in [0, 0.5, 1, -1, 2, .nan, .infinity] {
                    let color = wave.color(at: distance)
                    for part in [color.x, color.y, color.z] { #expect((-1e-9...1.000_001).contains(part)) }
                }
            }
        }
    }

    @Test(arguments: [false, true]) func withoutNewSoundTheWaveLiesDownInTime(isCalm: Bool) {
        let loud = picture(0.7)
        #expect(size(loud, age: 0.1, isCalm: isCalm) > 0.5)
        #expect(size(loud, age: loud.restAge, isCalm: isCalm) == 0)
        #expect(loud.restAge < 0.7)
    }

    @Test func newFramesContinueTheMovement() {
        let old = (0..<44).map { SoundFrame(level: Float($0 % 7) / 7, low: Float($0 % 3), mid: 0.5, high: Float($0 % 2)) }
        let new = [SoundFrame](repeating: SoundFrame(level: 1), count: 4)
        let before = StandingWave(SoundPicture(old, newest: 4), age: 0.1, isCalm: false)
        let after = StandingWave(SoundPicture(old + new, newest: 4), age: 0, isCalm: false)
        for (first, second) in zip(before.heights(.dome), after.heights(.dome)) { #expect(abs(first - second) < 1e-9) }
    }

    @Test func eachMixReachesItsFullHeightInTheMiddleAndIsHeldAtTheEnds() {
        let mixes: [(Float, Float, Float)] = [(1, 0, 0), (0.4, 0.4, 0.2), (0, 0.3, 0.7)]
        for (low, mid, high) in mixes {
            let wave = StandingWave(picture(0.4, low: low, mid: mid, high: high), age: 0.1, isCalm: false)
            for heights in [wave.heights(.line), wave.heights(.dome)] {
                #expect(heights.count == 241)
                #expect(abs(heights[0]) < 1e-9 && abs(heights[240]) < 1e-9)
                #expect(abs(heights[120] - wave.loudness(at: 0)) < 1e-9)
            }
        }
    }

    @Test func aSuddenSoundGlowsShortly() {
        var frames = [SoundFrame](repeating: SoundFrame(level: 0.6), count: 20)
        frames[19].attack = 1
        let picture = SoundPicture(frames, newest: 4)
        #expect(StandingWave(picture, age: 0.125, isCalm: false).glow > 0.7)
        #expect(StandingWave(picture, age: 0.7, isCalm: false).glow < 0.05)
        #expect(StandingWave(picture, age: 0.125, isCalm: true).glow == 0)
    }

    @Test func reducedMotionIsSteadyAndKeepsItsColour() {
        let wave = StandingWave(picture(0.6, low: 1, mid: 0), age: 0, isCalm: true)
        #expect(wave.swings(at: 0) == wave.swings(at: 0.3))
        #expect(wave.swings(at: 0) == [1, -1])
        let bright = StandingWave(picture(0.6, mid: 0, high: 1), age: 0, isCalm: true)
        #expect(wave.color(at: 0) != bright.color(at: 0))
    }

    /// In Full the line has no ground of its own. The window is about 0.92 to white in light mode, and up to 0.2 in dark mode.
    @Test func theLineIsClearOnTheWindowInLightAndDark() {
        func light(_ color: SIMD3<Double>) -> Double {
            let parts = [color.x, color.y, color.z].map { $0 <= 0.04045 ? $0 / 12.92 : pow(($0 + 0.055) / 1.055, 2.4) }
            return 0.2126 * parts[0] + 0.7152 * parts[1] + 0.0722 * parts[2]
        }
        let window = light(SIMD3<Double>(repeating: 0.92)), darkWindow = light(SIMD3<Double>(repeating: 0.2))
        for loudness: Float in [0, 0.25, 0.35, 0.7] {
            for low in 0...10 {
                for mid in 0...(10 - low) {
                    let sound = picture(loudness, low: Float(low) / 10, mid: Float(mid) / 10,
                                        high: Float(10 - low - mid) / 10)
                    let color = StandingWave(sound, age: 0, isCalm: true).color(at: 0)
                    let line = light(color * StandingWave.onLight)
                    let bright = light(color + (SIMD3<Double>(repeating: 1) - color) * StandingWave.whiteLine)
                    #expect((window + 0.05) / (line + 0.05) >= 3, "light mode, low \(low), middle \(mid)")
                    #expect((bright + 0.05) / (darkWindow + 0.05) >= 3, "dark mode, low \(low), middle \(mid)")
                }
            }
        }
    }
}
