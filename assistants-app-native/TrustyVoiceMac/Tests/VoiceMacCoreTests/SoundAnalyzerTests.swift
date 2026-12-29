import Foundation
import Testing
@testable import VoiceMacCore

@Suite struct SoundAnalyzerTests {
    private func tone(_ frequency: Double, _ loudness: Float = 0.2, count: Int = 48_000, rate: Double = 48_000) -> [Float] {
        (0..<count).map { loudness * Float(sin(2 * .pi * frequency * Double($0) / rate)) }
    }

    private func measure(_ samples: [Float], with analyzer: SoundAnalyzer = SoundAnalyzer(), rate: Double = 48_000) -> [SoundFrame] {
        samples.withUnsafeBufferPointer { analyzer.frames(of: $0, rate: rate) }
    }

    /// Built-in, telephone and Bluetooth microphones have different rates.
    @Test(arguments: [16_000.0, 44_100, 48_000]) func tonesOfEqualLoudnessLookDifferent(rate: Double) throws {
        let frames = [150.0, 1200, 5000].compactMap { measure(tone($0, rate: rate), rate: rate).last }
        try #require(frames.count == 3)
        for frame in frames { #expect(abs(frame.level - frames[0].level) < 0.02) }
        #expect(frames[0].low > 0.9)
        #expect(frames[1].mid > 0.9)
        #expect(frames[2].high > 0.9)
        let waves = frames.map {
            StandingWave(SoundPicture([SoundFrame](repeating: $0, count: 100), newest: 9), age: 0.1, isCalm: false)
        }
        for (first, second) in [(0, 1), (1, 2), (0, 2)] {
            let change = waves[first].color(at: 0) - waves[second].color(at: 0)
            #expect((change * change).sum().squareRoot() > 0.5)
            let heights = zip(waves[first].heights(.dome), waves[second].heights(.dome))
            #expect(heights.contains { abs($0 - $1) > 0.5 })
        }
    }

    /// Real samples at the loudness of a quiet laptop microphone, and the share of the height that each fills.
    @Test func speechFillsTheTraceAndRoomNoiseStaysFlat() {
        let cases: [(name: String, decibels: Double, least: Double, most: Double)] = [
            ("silence", -200, 0, 0), ("room noise", -50, 0, 0), ("louder room noise", -46, 0, 0),
            ("quiet speech", -42, 0.25, 0.4), ("normal speech", -34, 0.72, 0.84), ("loud speech", -18, 0.92, 0.96)]
        for item in cases {
            let amplitude = Float(pow(10, item.decibels / 20) * 2.0.squareRoot())
            for isCalm in [false, true] {
                let picture = SoundPicture(measure(tone(700, amplitude)), newest: 9)
                // As the app draws: moving 0.12 s after the last buffer, with Reduce Motion once, at its arrival.
                let height = StandingWave(picture, age: isCalm ? 0 : 0.12, isCalm: isCalm).heights(.line).map { abs($0) }.max() ?? 0
                #expect(height >= item.least && height <= item.most, "\(item.name): \(height)")
            }
        }
    }

    @Test func silenceStaysSilent() {
        let frames = measure([Float](repeating: 0, count: 9600))
        #expect(frames.count == 18)
        #expect(frames.allSatisfy { $0.level == 0 && $0.attack == 0 })
        #expect(SoundPicture(frames).isSilent)
    }

    @Test func aStepInLoudnessIsSuddenOnce() {
        let analyzer = SoundAnalyzer()
        _ = measure(tone(400, 0.005), with: analyzer)
        let loud = measure(tone(400, 0.4), with: analyzer)
        #expect(loud.prefix(3).contains { $0.attack > 0.8 })
        #expect(loud.suffix(40).allSatisfy { $0.attack == 0 })
    }

    @Test func oneCallNeverDoesMoreThanItsLimit() {
        let most = SoundAnalyzer.mostSamples / SoundAnalyzer.hop
        #expect(measure(tone(400, count: 1_000_000)).count == most)
        #expect(measure([]).isEmpty)
        #expect(measure(tone(400), rate: 0).isEmpty)
        #expect(measure(tone(400), rate: .nan).isEmpty)
    }

    /// macOS chooses the size of a buffer; it must not change the picture.
    @Test func theSizeOfTheBuffersDoesNotMatter() {
        let samples = tone(700, count: 14_400), small = SoundAnalyzer()
        var pieces: [SoundFrame] = []
        for start in stride(from: 0, to: samples.count, by: 333) {
            pieces += measure(Array(samples[start..<min(start + 333, samples.count)]), with: small)
        }
        #expect(pieces == measure(samples))
        #expect(pieces.first?.seconds == 512.0 / 48_000)
    }

    @Test func aBrokenSampleDoesNotStay() throws {
        let analyzer = SoundAnalyzer()
        #expect(measure([Float](repeating: .nan, count: 2048), with: analyzer).allSatisfy { $0.level == 0 })
        let last = try #require(measure(tone(1200), with: analyzer).last)
        #expect(last.mid > 0.9)
    }
}
