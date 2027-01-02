import Testing
import os
@testable import TrustyVoiceKit

/// 0.1 s of sound with the value `number` / 100; zero is digital silence.
func sound(_ number: Int) -> [Float] { Array(repeating: Float(number) / 100, count: 1_600) }

struct Refusal: Error {}

/// Holds its callers until it is opened, also when their task is cancelled, as a permission question does.
final class Gate: Sendable {
    private let isOpen = OSAllocatedUnfairLock(initialState: false)
    func open() { isOpen.withLock { $0 = true } }
    func wait() async { while !isOpen.withLock({ $0 }) { await Task.yield() } }
}

/// Notes the numbers of the sounds it gets.
final class FakeRequest: RecognitionRequest, @unchecked Sendable {
    private struct State {
        var heard: [Int] = []
        var ended = false, cancelled = false
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    private let lastResult: String?
    let send: @Sendable (RecognitionEvent) -> Void

    init(lastResult: String?, send: @escaping @Sendable (RecognitionEvent) -> Void) {
        self.lastResult = lastResult
        self.send = send
    }

    var heard: [Int] { state.withLock { $0.heard } }
    var ended: Bool { state.withLock { $0.ended } }
    var cancelled: Bool { state.withLock { $0.cancelled } }

    func say(_ text: String, final: Bool = false) { send(.result(.init(text: text, isFinal: final))) }

    func append(_ samples: [Float]) {
        let number = Int((samples[0] * 100).rounded())
        state.withLock { $0.heard.append(number) }
    }
    func endAudio() {
        state.withLock { $0.ended = true }
        if let lastResult { say(lastResult, final: true) }
    }
    func cancel() { state.withLock { $0.cancelled = true } }
}

final class FakeRecognizer: DictationRecognizer, @unchecked Sendable {
    private struct State {
        var requests: [FakeRequest] = []
        var asked = 0
        var isOnDeviceOnly = false
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    /// Without support an engine that must stay on the device refuses.
    var supportsOnDevice = true
    // Set before use.
    var refusal: (any Error)?
    var beginFailure: (any Error)?
    /// What every request answers when its audio ends.
    var lastResult: String?

    var requests: [FakeRequest] { state.withLock { $0.requests } }
    /// The running request. Without one the test fails and goes on; a crash would hide the tests after it.
    var lastRequest: FakeRequest {
        if let request = requests.last { return request }
        Issue.record("no recognition request was made")
        return FakeRequest(lastResult: nil) { _ in }
    }
    var asked: Int { state.withLock { $0.asked } }

    func requestAccess() async throws {
        state.withLock { $0.asked += 1 }
        if let refusal { throw refusal }
        if isOnDeviceOnly, !supportsOnDevice { throw DictationError.onDeviceRecognitionUnavailable }
    }
    var isOnDeviceOnly: Bool { state.withLock { $0.isOnDeviceOnly } }
    func onDeviceOnly() -> any DictationRecognizer {
        state.withLock { $0.isOnDeviceOnly = true }
        return self
    }
    func begin(_ receive: @escaping @Sendable (RecognitionEvent) -> Void) throws -> any RecognitionRequest {
        if let beginFailure { throw beginFailure }
        let request = FakeRequest(lastResult: lastResult, send: receive)
        state.withLock { $0.requests.append(request) }
        return request
    }
}

final class FakeAudio: DictationAudio, @unchecked Sendable {
    private struct State {
        var output: AsyncStream<DictationAudioEvent>.Continuation?
        var asked = 0, starts = 0, stops = 0, closes = 0
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    // Set before use.
    var access: @Sendable () async -> Bool = { true }
    var startFailure: (any Error)?
    var releaseFailure: (any Error)?
    /// The only call of `stop` that has the `releaseFailure`, counted from 1. Without it all have it.
    var failingStop: Int?
    /// Runs inside `start`, before the microphone opens or fails.
    var onStart: @Sendable () async -> Void = {}
    /// Sounds that arrive as soon as the microphone is open.
    var first = [1]
    /// Runs inside `stop`, before the microphone counts as closed.
    var onStop: @Sendable () async -> Void = {}
    /// Sounds that arrive after the stop.
    var tail: [Int] = []

    var asked: Int { state.withLock { $0.asked } }
    var starts: Int { state.withLock { $0.starts } }
    var stops: Int { state.withLock { $0.stops } }
    /// Calls of `stop` that are done.
    var closes: Int { state.withLock { $0.closes } }

    func requestAccess() async -> Bool {
        state.withLock { $0.asked += 1 }
        return await access()
    }
    func start() async throws -> AsyncStream<DictationAudioEvent> {
        state.withLock { $0.starts += 1 }
        await onStart()
        if let startFailure { throw startFailure }
        let (stream, output) = AsyncStream.makeStream(of: DictationAudioEvent.self)
        state.withLock { $0.output = output }
        for number in first { output.yield(.samples(sound(number))) }
        return stream
    }
    func send(_ event: DictationAudioEvent) { state.withLock { $0.output }?.yield(event) }
    func stop() async -> (any Error)? {
        let (number, output) = state.withLock { state in
            state.stops += 1
            defer { state.output = nil }
            return (state.stops, state.output)
        }
        for number in tail { output?.yield(.samples(sound(number))) }
        output?.yield(.ended(isComplete: true))
        output?.finish()
        await onStop()
        state.withLock { $0.closes += 1 }
        return failingStop == nil || failingStop == number ? releaseFailure : nil
    }
}

/// Time moves only in `advance`. Every advance wakes the sleeper once, even when it sleeps later.
final class ManualClock: DictationClock, @unchecked Sendable {
    private struct State {
        var now = Duration.zero
        var advanced = false
        var sleeper: CheckedContinuation<Void, any Error>?
    }
    private let state = OSAllocatedUnfairLock(initialState: State())

    var now: Duration { state.withLock { $0.now } }

    func advance(by duration: Duration) {
        let sleeper = state.withLock { state in
            state.now += duration
            defer { state.sleeper = nil }
            state.advanced = state.sleeper == nil
            return state.sleeper
        }
        sleeper?.resume()
    }

    func sleep(for duration: Duration) async throws {
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, any Error>) in
                // Asked inside the lock: a cancel after it finds the sleeper.
                let (wakes, cancelled) = state.withLock { state -> (Bool, Bool) in
                    let cancelled = Task.isCancelled
                    if cancelled || state.advanced {
                        state.advanced = false
                        return (true, cancelled)
                    }
                    state.sleeper = continuation
                    return (false, false)
                }
                guard wakes else { return }
                if cancelled { continuation.resume(throwing: CancellationError()) } else { continuation.resume() }
            }
        } onCancel: {
            let sleeper = state.withLock { state in
                defer { state.sleeper = nil }
                return state.sleeper
            }
            sleeper?.resume(throwing: CancellationError())
        }
    }
}
