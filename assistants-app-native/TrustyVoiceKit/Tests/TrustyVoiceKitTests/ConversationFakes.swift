import Foundation
import os
@testable import TrustyVoiceKit

/// A microphone and a player without sound. Audio counts as heard at once unless `holdsAudio`.
final class FakeVoiceAudio: VoiceAudio, @unchecked Sendable {
    private struct State {
        var output: AsyncStream<DictationAudioEvent>.Continuation?
        var asked = 0, starts = 0, stops = 0, playerStops = 0
        var played: [Int] = []
        var waiting: [@Sendable (Bool) -> Void] = []
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    // Set before use.
    var access: @Sendable () async -> Bool = { true }
    var startFailure: (any Error)?
    var playFailure: (any Error)?
    var holdsAudio = false
    var releaseFailure: (any Error)?
    /// Runs inside `stop`, before the microphone closes.
    var onStop: @Sendable () async -> Void = {}
    /// Runs inside `stopPlayback`.
    var onStopPlayback: @Sendable () -> Void = {}

    var asked: Int { state.withLock { $0.asked } }
    var starts: Int { state.withLock { $0.starts } }
    var stops: Int { state.withLock { $0.stops } }
    var playerStops: Int { state.withLock { $0.playerStops } }
    /// The length of every piece of audio that the player got.
    var played: [Int] { state.withLock { $0.played } }
    var isOpen: Bool { state.withLock { $0.output != nil } }
    let latency = VoiceLatency()
    var output = VoiceOutput()

    func send(_ event: DictationAudioEvent) { state.withLock { $0.output }?.yield(event) }

    func requestAccess() async -> Bool {
        state.withLock { $0.asked += 1 }
        return await access()
    }
    func start() async throws -> AsyncStream<DictationAudioEvent> {
        state.withLock { $0.starts += 1 }
        if let startFailure { throw startFailure }
        let (stream, output) = AsyncStream.makeStream(of: DictationAudioEvent.self)
        state.withLock { $0.output = output }
        output.yield(.samples(sound(1)))
        return stream
    }
    func stop() async -> (any Error)? {
        state.withLock { $0.stops += 1 }
        await onStop()
        let output = state.withLock { state in
            defer { state.output = nil }
            return state.output
        }
        output?.finish()
        return releaseFailure
    }
    func play(_ samples: [Float], done: @escaping @Sendable (Bool) -> Void) throws {
        if let playFailure { throw playFailure }
        let holds = holdsAudio
        state.withLock {
            $0.played.append(samples.count)
            if holds { $0.waiting.append(done) }
        }
        if !holds { done(true) }
    }
    func pausePlayback() {}
    func resumePlayback() {}
    func stopPlayback() {
        onStopPlayback()
        state.withLock {
            $0.playerStops += 1
            $0.waiting = []
        }
    }
}

/// Speaks each text as one piece of audio with one sample per character. "fail" fails.
struct FakeSpeech: SpeechSource {
    let sampleRate = 10.0
    func audio(for text: String) -> AsyncThrowingStream<[Float], any Error> {
        AsyncThrowingStream { output in
            if text.contains("fail") {
                output.finish(throwing: Refusal())
            } else {
                output.yield(Array(repeating: 0.5, count: text.count))
                output.finish()
            }
        }
    }
}
