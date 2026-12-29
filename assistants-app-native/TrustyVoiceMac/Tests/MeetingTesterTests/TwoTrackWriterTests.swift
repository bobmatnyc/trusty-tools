import Foundation
import Testing
@testable import MeetingTester

struct TwoTrackWriterTests {
    private let me = FakeFile(), others = FakeFile()

    private func writer(start: Double = 100, maximum: Double = 10_800) throws -> TwoTrackWriter {
        let me = me, others = others
        return try TwoTrackWriter(start: start, maximumSeconds: maximum, create: { $0 == .me ? me : others }, heard: { _ in })
    }

    /// One clock is 0.4 percent fast and one as much slow: the error of two hours with usual devices, in two minutes.
    @Test func theTracksDoNotDriftApart() throws {
        let writer = try self.writer()
        for (track, error) in [(MeetingTrack.me, 0.004), (MeetingTrack.others, -0.004)] {
            let length = 0.1 / (1 + error)
            // The piece in which second 110 is.
            let marked = Int(110 / length), place = Int((110 - Double(marked) * length) / length * 1_600)
            for piece in 0..<Int(120 / length) {
                var samples = [Float](repeating: 0.1, count: 1_600)
                if piece == marked { samples[place] = 1 }
                let start = 100 + Double(piece) * length
                writer.take(TimedSound(track: track, samples: samples, rate: 16_000, start: start, arrival: start + length))
            }
        }
        #expect(writer.finish(at: 220))
        let first = try #require(me.samples.firstIndex(of: 32_767)), second = try #require(others.samples.firstIndex(of: 32_767))
        #expect(abs(Double(first) / 16_000 - 110) < 0.04)
        #expect(abs(Double(second) / 16_000 - 110) < 0.04)
        #expect(abs(first - second) < 1_600, "a tenth of a second")
        #expect(me.finished == 120 * 32_000 && others.finished == 120 * 32_000)
    }

    /// Headphones with another sample rate come in the middle, and for a while there is no device at all.
    @Test func aChangedDeviceLeavesSilenceAndKeepsTheTime() throws {
        let writer = try self.writer()
        for tenth in 0..<10 { writer.take(sound(.me, 100 + Double(tenth) / 10, 0.1, rate: 48_000)) }
        for tenth in 30..<40 { writer.take(sound(.me, 100 + Double(tenth) / 10, 0.1, rate: 24_000)) }
        let report = writer.report(at: 106)
        #expect(others.data.count == 4 * 32_000, "a track without a device is filled too, two seconds behind")
        #expect(report.lastHeard[.others] == nil)
        #expect(abs((report.lastHeard[.me] ?? 0) - 4) < 0.01)
        _ = writer.finish(at: 106)
        let samples = me.samples
        #expect(samples.count == 6 * 16_000 && others.samples.count == samples.count)
        #expect(samples[8_000] > 10_000)
        #expect(samples[(18_000)..<(46_000)].allSatisfy { $0 == 0 })
        #expect(samples[56_000] > 10_000)
        #expect(samples[66_000...].allSatisfy { $0 == 0 })
    }

    @Test(arguments: [nil, 0, 1_000_000, Double.nan] as [Double?]) func aWrongTimeDoesNotMoveTheTrack(time: Double?) throws {
        let writer = try self.writer()
        writer.take(TimedSound(track: .me, samples: [Float](repeating: 0.5, count: 16_000), rate: 16_000, start: time, arrival: 103))
        try #require(me.samples.count == 3 * 16_000)
        #expect(me.samples[31_000] == 0 && me.samples[33_000] > 10_000)
    }

    @Test func nothingFromBeforeTheStartOrAfterTheEnd() throws {
        let writer = try self.writer()
        writer.take(sound(.me, 98, 1))
        #expect(me.data.isEmpty)
        writer.take(sound(.me, 99.5, 1))
        #expect(me.samples.count == 8_000)
        writer.take(sound(.me, 100.5, 2))
        #expect(writer.finish(at: 101))
        #expect(me.finished == 32_000 && others.finished == 32_000)
    }

    @Test func theFilesEndAtTheLimit() throws {
        let writer = try self.writer(maximum: 2)
        writer.take(sound(.me, 100, 5))
        #expect(writer.report(at: 105).seconds == 2)
        _ = writer.finish(at: 105)
        #expect(me.finished == 64_000 && others.finished == 64_000)
    }

    @Test func theFilesAreCompleteEveryTwoSeconds() throws {
        let writer = try self.writer()
        for second in 0..<5 { writer.take(sound(.me, 100 + Double(second), 1)) }
        #expect(me.saves == [64_000, 128_000])
    }

    @Test func aFullDiskKeepsWhatWasSaved() throws {
        me.space = 40_000
        let writer = try self.writer()
        writer.take(sound(.me, 100, 1))
        writer.take(sound(.me, 101, 1))
        #expect(writer.report(at: 102).hasFailed)
        _ = writer.finish(at: 102)
        #expect(me.finished == 32_000)
    }
}
