import Foundation
import LocalSpeech

/// Why: the rolling transcription cuts the sound at many places, and its tests must know what is heard in each part.
/// What: an engine that knows the whole text with its times. `sound` marks each sample with its own place, so this finds
/// out which part it got and hears the words in it, relative to its first sample. Of a word that is cut at an edge it hears a wrong
/// piece. Zeros are silence, and only zeros give no words.
/// Test: `FakeTimedRecognizerTests`
@MainActor public final class FakeTimedRecognizer: TimedRecognizer {
    public typealias Word = (text: String, start: Double, end: Double)

    public nonisolated let minimumSamples = 4_800
    /// In seconds from the start of the recording.
    public var script: [Word]
    /// Changes the heard words, for example their times. It gets the number of the pass, from 1.
    public var change: (_ words: [Word], _ pass: Int) -> [Word] = { words, _ in words }
    /// Every pass throws it, if `fails` says so.
    public var error: (any Error)?
    /// Which passes fail, by their place in the recording. All of them, unless a test sets it.
    public var fails: (ClosedRange<Double>) -> Bool = { _ in true }
    /// A pass waits until `letGo`, also when it is cancelled, as Core ML does.
    public var hangs = false
    /// The place of each pass in the recording, in seconds. Nil when there was only silence.
    public private(set) var passes: [ClosedRange<Double>?] = []
    /// The samples of each pass, with the silence that was added.
    public private(set) var lengths: [Int] = []
    /// Passes that wait now.
    public private(set) var hanging = 0
    /// The most passes at the same time.
    public private(set) var mostAtOnce = 0
    public var loadFails = false
    /// A load waits until `letGo`.
    public var loadHangs = false
    public private(set) var loads = 0
    public private(set) var isLoaded = false
    private var running = 0

    public init(_ script: [Word] = []) { self.script = script }

    /// Sound of this length, silent in `silence`, at most 500 seconds.
    public nonisolated static func sound(seconds: Double, silence: [Range<Double>] = []) -> [Float] {
        var samples = (0..<Int(min(seconds, 500) * 16_000)).map { Float(half + $0) / Float(half * 2) }
        for part in silence {
            let first = min(max(Int(part.lowerBound * 16_000), 0), samples.count)
            for index in first..<max(first, min(Int(part.upperBound * 16_000), samples.count)) { samples[index] = 0 }
        }
        return samples
    }

    /// Words of the same length with the same pause between them.
    public nonisolated static func words(_ text: String, from start: Double = 0, length: Double = 0.3, pause: Double = 0.1) -> [Word] {
        text.split(separator: " ").enumerated().map { index, word in
            let begin = start + Double(index) * (length + pause)
            return (String(word), begin, begin + length)
        }
    }

    /// 2^23: up to here a `Float` between 0.5 and 1 is exact.
    private nonisolated static let half = 8_388_608

    public func letGo() { (hangs, loadHangs) = (false, false) }

    public func load(from folder: URL) async throws {
        loads += 1
        while loadHangs { _ = await Task { try? await Task.sleep(for: .milliseconds(1)) }.value }
        if loadFails { throw FakeFault() }
        isLoaded = true
    }

    public func unload() async { isLoaded = false }
    public func text(of samples: [Float]) async throws -> String { try await words(of: samples).map(\.text).joined(separator: " ") }

    public func words(of samples: [Float]) async throws -> [Word] {
        lengths.append(samples.count)
        running += 1
        mostAtOnce = max(mostAtOnce, running)
        defer { running -= 1 }
        var heard: [Word] = [], place: ClosedRange<Double>?
        if let index = samples.firstIndex(where: { $0 != 0 }), let last = samples.lastIndex(where: { $0 != 0 }) {
            let first = Int(samples[index] * Float(Self.half * 2)) - Self.half - index
            let start = Double(first) / 16_000, end = Double(first + last + 1) / 16_000
            place = start...end
            heard = script.compactMap { Self.part(of: $0, from: start, to: end) }
        }
        passes.append(place)
        heard = change(heard, passes.count)
        if hangs {
            hanging += 1
            while hangs { _ = await Task { try? await Task.sleep(for: .milliseconds(1)) }.value }
            hanging -= 1
        }
        if let error, let place, fails(place) { throw error }
        return heard
    }

    private static func part(of word: Word, from start: Double, to end: Double) -> Word? {
        let first = max(word.start, start), last = min(word.end, end)
        // The places of samples are rounded.
        guard last - first > 0.01 else { return nil }
        let isWhole = last - first > word.end - word.start - 0.001
        return (isWhole ? word.text : "piece", first - start, last - start)
    }
}
