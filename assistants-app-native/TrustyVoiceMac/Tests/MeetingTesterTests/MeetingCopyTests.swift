import Foundation
import Testing
@testable import MeetingTester

/// The limit is for a copy that never ends.
@Suite(.timeLimit(.minutes(1))) struct MeetingCopyTests {
    private static let limit = 1_000_000

    /// All sound of a closed copy.
    private func all(_ copy: MeetingCopy) async -> [MeetingTrack: [Float]] {
        var found: [MeetingTrack: [Float]] = [:]
        for (track, sound) in copy.sounds {
            found[track] = []
            for await samples in sound { found[track]? += samples }
        }
        return found
    }

    /// Two clocks, other rates and a gap: each sample is where the file of the recording has it.
    @Test func theCopyHasTheTimesOfTheFiles() async throws {
        let me = FakeFile(), others = FakeFile()
        let writer = try TwoTrackWriter(start: 100, maximumSeconds: 600, create: { $0 == .me ? me : others }, heard: { _ in })
        let copy = try MeetingCopy(start: 100, maximumSeconds: 600, tracks: MeetingTrack.allCases)
        var pieces = (0..<100).map { sound(.me, 100 + Double($0) * 0.0996, 0.1, level: 0.25, rate: 16_000) }
        pieces += (0..<20).map { sound(.others, 101 + Double($0) / 10, 0.1, rate: 48_000) }
        pieces += (0..<20).map { sound(.others, 106 + Double($0) / 10, 0.1, rate: 24_000) }
        for piece in pieces {
            writer.take(piece)
            copy.add(piece, limit: Self.limit)
        }
        _ = writer.report(at: 112)
        let isWhole = await copy.follow(to: 112)
        #expect(isWhole)
        copy.close()
        let found = await all(copy)
        for (track, file) in [(MeetingTrack.me, me), (.others, others)] {
            let samples = try #require(found[track])
            #expect(samples.count == file.samples.count && samples.count == 10 * 16_000)
            let steps: [Int16] = samples.map { Int16(($0 * 32_767).rounded()) }
            #expect(steps == file.samples)
        }
        let second = try #require(found[.others])
        #expect(second[8_000] == 0 && second[24_000] > 0.4 && second[72_000] == 0 && second[104_000] > 0.4)
    }

    @Test func aTrackWithoutADeviceGetsSilenceSoThatTheOtherIsNotAhead() async throws {
        let copy = try MeetingCopy(start: 0, maximumSeconds: 600, tracks: MeetingTrack.allCases)
        copy.add(sound(.me, 0, 8), limit: Self.limit)
        let isWhole = await copy.follow(to: 10)
        #expect(isWhole)
        copy.close()
        let found = await all(copy)
        #expect(found[.others] == [Float](repeating: 0, count: 8 * 16_000))
        #expect(found[.me]?.count == 8 * 16_000)
    }

    /// A gap that nobody sees is worse than an end.
    @Test func soundThatCannotWaitEndsTheCopyAndSaysSo() async throws {
        let slowLoop = try MeetingCopy(start: 0, maximumSeconds: 600, tracks: [.me], limit: 2)
        for second in 0..<3 { slowLoop.add(sound(.me, Double(second), 1), limit: Self.limit) }
        let isLoopWhole = await slowLoop.follow(to: 3)
        #expect(!isLoopWhole)
        let slowWriter = try MeetingCopy(start: 0, maximumSeconds: 600, tracks: [.me])
        slowWriter.add(sound(.me, 0, 1), limit: 0)
        let isWriterWhole = await slowWriter.follow(to: 1)
        #expect(!isWriterWhole)
        let found = await all(slowWriter)
        #expect(found[.me] == [Float]())
    }

    @Test func aClosedCopyTakesNothing() async throws {
        let copy = try MeetingCopy(start: 0, maximumSeconds: 600, tracks: [.me])
        copy.close()
        copy.add(sound(.me, 0, 1), limit: Self.limit)
        _ = await copy.follow(to: 1)
        let found = await all(copy)
        #expect(found[.me] == [Float]())
    }
}
