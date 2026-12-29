import AVFAudio
import Testing
@testable import TrustyVoiceKit

/// Keeps the receiver of every run, so that a test can send audio from a finished one.
private final class TwoRunSource: CaptureSource, @unchecked Sendable {
    var receivers: [@Sendable (SourceEvent) -> Void] = []
    func requestAccess() async -> Bool { true }
    func start(_ receive: @escaping @Sendable (SourceEvent) -> Void) throws { receivers.append(receive) }
    func restart() throws {}
    func drain(_ completion: @escaping @Sendable (Bool) -> Void) { completion(true) }
    func stop() throws {}
}

@Suite(.timeLimit(.minutes(1)))
struct EarlierRunProbe {
    @Test func audioFromAnEarlierRunIsDropped() async throws {
        let source = TwoRunSource()
        let capture = StreamingCapture(source: source)
        let first = try await capture.start()
        await capture.stop()
        for await _ in first {}
        let second = try await capture.start()
        source.receivers[0](.buffer(buffer([99])))
        source.receivers[1](.buffer(buffer([1])))
        await capture.stop()
        var samples: [Float] = []
        for await case .audio(let chunk) in second { samples += chunk.samples }
        #expect(samples == [1])
    }
}
