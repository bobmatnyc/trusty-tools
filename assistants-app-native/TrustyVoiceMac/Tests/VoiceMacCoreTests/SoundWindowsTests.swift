import Foundation
import LocalSpeech
import Testing
@testable import VoiceMacCore

/// Whisper's windows in small: hears a word only when it lies wholly in one window of 30 seconds.
private struct WindowedRecognizer: PartRecognizer {
    let minimumSamples = 0
    let words: [SpokenPart]
    func load(from folder: URL) async throws {}
    func unload() async {}
    func parts(of samples: [Float], edges: [Int]) async throws -> [SpokenPart] {
        var heard: [SpokenPart] = []
        for (start, end) in zip([0] + edges, edges + [samples.count]) {
            for from in stride(from: start, to: end, by: 480_000) {
                let first = Double(from) / 16_000, last = Double(min(from + 480_000, end)) / 16_000
                heard += words.filter { $0.start >= first && $0.end <= last }
            }
        }
        return heard
    }
}

/// Speech and pauses in turn, in seconds. It starts with speech.
private func speech(_ lengths: Double...) -> [Float] { speech(lengths) }

private func speech(_ lengths: [Double]) -> [Float] {
    var samples: [Float] = []
    for (index, length) in lengths.enumerated() { samples += sound(length, index % 2 == 0 ? 0.1 : 0) }
    return samples
}

/// Speech and pauses, and the edges. The pause ends before, lies on or starts after the 30 s; the second row is
/// the clip that lost "But".
private let cuts: [([Double], [Double])] = [
    ([28, 1, 10], [28.5]), ([25.8, 3.2, 15.6], [27.4]), ([29, 2, 10], [30]), ([29.8, 1, 10], [30]),
    ([20, 0.4, 10.1, 1, 5], [20.2]), ([5, 1, 29, 1, 9], [5.5, 35.5])
]

@MainActor struct SoundWindowsTests {
    let recognizer = FakePartRecognizer()

    /// The edges that the recognizer gets, and whether the text may miss words.
    private func cut(_ samples: [Float]) async throws -> (edges: [Int], mayMissWords: Bool) {
        recognizer.found = [SpokenPart(" Words.", from: 0, to: 1)]
        let found = try await recognizer.recognition(of: samples)
        #expect(found.text == "Words.")
        #expect(found.isUncertain == found.mayMissWords)
        return (recognizer.edges, found.mayMissWords)
    }

    private func samples(_ seconds: [Double]) -> [Int] { seconds.map { Int(($0 * 16_000).rounded()) } }

    @Test(arguments: [17.0, 18.0]) func upTo30SecondsNothingIsCut(end: Double) async throws {
        let found = try await cut(speech(10, 2, end))
        #expect(found.edges == [])
        #expect(!found.mayMissWords)
    }

    @Test(arguments: cuts)
    func theEdgeLiesInAPause(lengths: [Double], edges: [Double]) async throws {
        let found = try await cut(speech(lengths))
        #expect(found.edges == samples(edges))
        #expect(!found.mayMissWords)
    }

    @Test func aLongPauseIsBetterThanALaterShortOne() async throws {
        #expect(try await cut(speech(16, 1, 10, 0.3, 10)).edges == samples([16.5]))
    }

    @Test func severalWindowsLoseAndDoubleNoWord() async throws {
        let sound = speech(25, 1, 24, 1, 24, 1, 24)
        #expect(try await cut(sound).edges == samples([25.5, 50.5, 75.5]))
        let words = [SpokenPart(" One", from: 24, to: 25), SpokenPart(" two", from: 29.8, to: 30.2),
                     SpokenPart(" three", from: 49, to: 50), SpokenPart(" four", from: 51, to: 52),
                     SpokenPart(" five", from: 59.9, to: 60.1), SpokenPart(" six.", from: 89.8, to: 90.2)]
        let found = try await WindowedRecognizer(words: words).recognition(of: sound)
        #expect(found.text == "One two three four five six." && !found.isUncertain && found.doubts.isEmpty)
    }

    /// Stops inside a word are shorter than a pause.
    @Test func withoutAPauseTheTextMayMissWords() async throws {
        for sound in [speech(40), speech(20, 0.15, 20)] {
            let found = try await cut(sound)
            #expect(found.edges == [])
            #expect(found.mayMissWords)
        }
        let late = try await cut(speech(35, 1, 10))
        #expect(late.edges == samples([35.5]))
        #expect(late.mayMissWords)
    }

    @Test func quietSpeechIsNoPause() async throws {
        let quiet = sound(2, 0.0035)
        let withPause = try await cut(speech(10, 0.4, 15.6) + quiet + sound(12, 0.1))
        #expect(withPause.edges == samples([10.2]))
        #expect(!withPause.mayMissWords)
        let without = try await cut(sound(26, 0.1) + quiet + sound(12, 0.1))
        #expect(without.edges == [])
        #expect(without.mayMissWords)
    }

    @Test func aWordJustAfterTheLastEdgeStays() async throws {
        let sound = speech(29, 0.9, 0.2)
        #expect(try await cut(sound).edges == samples([29.45]))
        let words = [SpokenPart(" Come on Friday.", from: 0, to: 29), SpokenPart(" Yes.", from: 29.9, to: 30.1)]
        let found = try await WindowedRecognizer(words: words).recognition(of: sound)
        #expect(found.text == "Come on Friday. Yes." && !found.isUncertain && found.doubts.isEmpty)
    }

    /// The first pause is not cut again and again in halves.
    @Test func aLongSilenceNeedsFewEdges() async throws {
        #expect(try await cut(speech(5, 35, 28)).edges == samples([22.5, 39.9]))
        #expect(try await cut(speech(5, 100, 5)).edges == samples([30, 60, 82.5]))
    }
}
