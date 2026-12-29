import AVFAudio
import os
import Testing
@testable import TrustyVoiceKit

/// Stands in for the microphone. Each hook scripts one call; `send` plays the audio thread.
final class FakeSource: CaptureSource, @unchecked Sendable {
    struct Refused: Error {}
    private struct State {
        var receive: (@Sendable (SourceEvent) -> Void)?
        var starts = 0, restarts = 0, stops = 0
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    var access: @Sendable () async -> Bool = { true }
    var onStart: @Sendable (FakeSource) throws -> Void = { _ in }
    var onRestart: @Sendable () throws -> Void = {}
    var onDrain: @Sendable (FakeSource, @escaping @Sendable (Bool) -> Void) -> Void = { $1(true) }
    var onStop: @Sendable () throws -> Void = {}

    var starts: Int { state.withLock { $0.starts } }
    var restarts: Int { state.withLock { $0.restarts } }
    var stops: Int { state.withLock { $0.stops } }

    func send(_ event: SourceEvent) { state.withLock { $0.receive }?(event) }
    func send(_ samples: [Float]) { send(.buffer(buffer(samples))) }

    func requestAccess() async -> Bool { await access() }
    func start(_ receive: @escaping @Sendable (SourceEvent) -> Void) throws {
        state.withLock { $0.receive = receive; $0.starts += 1 }
        try onStart(self)
    }
    func restart() throws {
        state.withLock { $0.restarts += 1 }
        try onRestart()
    }
    func drain(_ completion: @escaping @Sendable (Bool) -> Void) { onDrain(self, completion) }
    func stop() throws {
        state.withLock { $0.stops += 1 }
        try onStop()
    }
}

func buffer(_ samples: [Float], rate: Double = 16_000) -> AVAudioPCMBuffer {
    let format = AVAudioFormat(standardFormatWithSampleRate: rate, channels: 1)!
    let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(max(1, samples.count)))!
    buffer.frameLength = AVAudioFrameCount(samples.count)
    for (index, sample) in samples.enumerated() { buffer.floatChannelData![0][index] = sample }
    return buffer
}

private let refused = CaptureError.Cause(FakeSource.Refused())

private func collect(_ stream: AsyncStream<CaptureEvent>) async -> [CaptureEvent] {
    var events: [CaptureEvent] = []
    for await event in stream { events.append(event) }
    return events
}

private func chunk(_ index: Int, _ start: Int, _ samples: [Float]) -> CaptureEvent {
    .audio(CaptureChunk(index: index, startFrame: start, samples: samples))
}

private func stopped(_ chunks: Int, _ frames: Int, tail: Bool = true, release: CaptureError? = nil) -> CaptureEvent {
    .stopped(CaptureSummary(chunkCount: chunks, frameCount: frames, isTailComplete: tail, sessionReleaseError: release))
}

@Suite(.timeLimit(.minutes(1)))
struct StreamingCaptureTests {
    let source = FakeSource()

    @Test func deliversChunksInOrderFromTheFirstBuffer() async throws {
        // The first buffer arrives before start() has returned.
        source.onStart = { $0.send([0]) }
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        for value in 1..<500 { source.send([Float(value), 0]) }
        await capture.stop()
        let events = await collect(stream)
        var expected = [chunk(0, 0, [0])]
        for value in 1..<500 { expected.append(chunk(value, value * 2 - 1, [Float(value), 0])) }
        #expect(events == expected + [stopped(500, 999)])
    }

    @Test func stopDeliversAudioStillBufferedInTheSource() async throws {
        source.onDrain = { source, done in
            DispatchQueue.global().asyncAfter(deadline: .now() + 0.05) {
                source.send([3, 4])
                done(true)
            }
        }
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send([1, 2])
        let summary = await capture.stop()
        #expect(await collect(stream) == [chunk(0, 0, [1, 2]), chunk(1, 2, [3, 4]), stopped(2, 4)])
        #expect(summary?.frameCount == 4)
        #expect(source.stops == 1)
    }

    @Test func stopFlushesTheConverter() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        for _ in 0..<10 { source.send(.buffer(buffer(Array(repeating: 0.5, count: 4_800), rate: 48_000))) }
        let summary = try #require(await capture.stop())
        // 48 000 frames at 48 kHz are exactly one second.
        #expect(summary.frameCount == 16_000)
        var frames = 0
        for case .audio(let chunk) in await collect(stream) { frames += chunk.samples.count }
        #expect(frames == summary.frameCount)
    }

    @Test func stopReportsAnIncompleteTail() async throws {
        source.onDrain = { $1(false) }
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        await capture.stop()
        #expect(await collect(stream) == [stopped(0, 0, tail: false)])
    }

    @Test func stopReportsASessionReleaseFailure() async throws {
        source.onStop = { throw FakeSource.Refused() }
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        await capture.stop()
        #expect(await collect(stream) == [stopped(0, 0, release: .sessionReleaseFailed(refused))])
    }

    @Test func stopWithoutStartReturnsNil() async {
        #expect(await StreamingCapture(source: source).stop() == nil)
        #expect(source.stops == 0)
    }

    @Test func concurrentStopsShareOneResult() async throws {
        source.onDrain = { _, done in DispatchQueue.global().asyncAfter(deadline: .now() + 0.1) { done(true) } }
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send([1])
        async let first = capture.stop()
        async let second = capture.stop()
        let results = await [first, second]
        #expect(results[0]?.frameCount == 1)
        #expect(results[0] == results[1])
        #expect(await collect(stream) == [chunk(0, 0, [1]), stopped(1, 1)])
        #expect(source.stops == 1)
    }

    @Test func restartAfterStop() async throws {
        let capture = StreamingCapture(source: source)
        for value in [Float(1), 2] {
            let stream = try await capture.start()
            source.send([value])
            await capture.stop()
            // A buffer that arrives late must not reach the next run.
            source.send([99])
            #expect(await collect(stream) == [chunk(0, 0, [value]), stopped(1, 1)])
        }
        #expect(source.starts == 2)
    }

    @Test func startFailureThrowsAndAllowsAnotherStart() async throws {
        source.onStart = { _ in throw FakeSource.Refused() }
        let capture = StreamingCapture(source: source)
        await #expect(throws: CaptureError.startFailed(refused)) { try await capture.start() }
        #expect(source.stops == 1)
        source.onStart = { $0.send([1]) }
        let stream = try await capture.start()
        await capture.stop()
        #expect(await collect(stream) == [chunk(0, 0, [1]), stopped(1, 1)])
    }

    @Test func deniedPermissionThrows() async {
        source.access = { false }
        let capture = StreamingCapture(source: source)
        await #expect(throws: CaptureError.microphonePermissionDenied) { try await capture.start() }
        #expect(source.starts == 0)
    }

    @Test func stopDuringThePermissionPromptPreventsCapture() async {
        let capture = StreamingCapture(source: source)
        source.access = {
            await capture.stop()
            return true
        }
        await #expect(throws: CaptureError.stoppedBeforeStart) { try await capture.start() }
        #expect(source.starts == 0)
        source.access = { true } // break the test's retain cycle
    }

    @Test func secondStartIsRefused() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        await #expect(throws: CaptureError.alreadyRunning) { try await capture.start() }
        source.send([1])
        await capture.stop()
        #expect(await collect(stream) == [chunk(0, 0, [1]), stopped(1, 1)])
    }

    @Test func interruptionPausesUntilResume() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send([1])
        source.send(.interruptionBegan)
        // The hardware is reconfigured while paused; only resume() may restart it.
        source.send(.configurationChanged)
        source.send(.interruptionEnded(shouldResume: true))
        try await capture.resume()
        #expect(source.restarts == 1)
        source.send([2])
        await capture.stop()
        #expect(await collect(stream) == [
            chunk(0, 0, [1]), .interruptionBegan, .interruptionEnded(shouldResume: true), .inputRestarted,
            chunk(1, 1, [2]), stopped(2, 2)
        ])
    }

    /// Also when a second interruption begins before the resume.
    @Test func soundDuringAnInterruptionIsDropped() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send([1])
        source.send(.interruptionBegan)
        source.send([2])
        source.send(.interruptionBegan)
        source.send([3])
        try await capture.resume()
        source.send([4])
        await capture.stop()
        #expect(await collect(stream) == [
            chunk(0, 0, [1]), .interruptionBegan, .interruptionBegan, .inputRestarted, chunk(1, 1, [4]), stopped(2, 2)
        ])
    }

    @Test func interruptionDeliversTheConverterTailFirst() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send(.buffer(buffer(Array(repeating: 0.5, count: 48_000), rate: 48_000)))
        source.send(.interruptionBegan)
        await capture.stop()
        let events = await collect(stream)
        let before = events.prefix { $0 != .interruptionBegan }
        var frames = 0
        for case .audio(let chunk) in before { frames += chunk.samples.count }
        #expect(frames == 16_000)
        #expect(events.count == before.count + 2)
    }

    @Test func failedResumeStaysPaused() async throws {
        source.onRestart = { throw FakeSource.Refused() }
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send(.interruptionBegan)
        await #expect(throws: CaptureError.resumeFailed(refused)) { try await capture.resume() }
        source.onRestart = {}
        try await capture.resume()
        source.send([1])
        await capture.stop()
        #expect(await collect(stream) == [.interruptionBegan, .inputRestarted, chunk(0, 0, [1]), stopped(1, 1)])
        await #expect(throws: CaptureError.notRunning) { try await capture.resume() }
    }

    @Test func routeChangeIsReportedInOrder() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send([1])
        source.send(.routeChanged(.oldDeviceUnavailable))
        source.send([2])
        await capture.stop()
        #expect(await collect(stream) == [
            chunk(0, 0, [1]), .routeChanged(.oldDeviceUnavailable), chunk(1, 1, [2]), stopped(2, 2)
        ])
        #expect(source.restarts == 0)
    }

    @Test func configurationChangeRestartsTheInput() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send([1])
        source.send(.configurationChanged)
        source.send([2])
        await capture.stop()
        #expect(await collect(stream) == [chunk(0, 0, [1]), .inputRestarted, chunk(1, 1, [2]), stopped(2, 2)])
        #expect(source.restarts == 1)
    }

    @Test func failedRestartEndsTheStream() async throws {
        source.onRestart = { throw FakeSource.Refused() }
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send([1])
        source.send(.configurationChanged)
        #expect(await collect(stream) == [chunk(0, 0, [1]), .failed(.restartFailed(refused))])
        #expect(source.stops == 1)
        #expect(await capture.stop() == nil)
    }

    @Test func mediaServicesResetEndsTheStream() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send(.mediaServicesReset)
        #expect(await collect(stream) == [.failed(.mediaServicesReset)])
        #expect(source.stops == 1)
    }

    @Test func failureDuringStopAnswersTheCaller() async throws {
        source.onDrain = { source, _ in source.send(.mediaServicesReset) }
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        #expect(await capture.stop() == nil)
        #expect(await collect(stream) == [.failed(.mediaServicesReset)])
    }

    @Test func unusableAudioEndsTheStream() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send(.buffer(unconvertibleBuffer()))
        let events = await collect(stream)
        guard case .failed(.conversionFailed) = events.last else {
            Issue.record("expected conversionFailed, got \(events)")
            return
        }
        #expect(source.stops == 1)
    }

    @Test func cancelledReaderReleasesTheMicrophone() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        let reader = Task { await collect(stream) }
        reader.cancel()
        _ = await reader.value
        while source.stops == 0 { try await Task.sleep(for: .milliseconds(5)) }
        #expect(await capture.stop()?.isTailComplete == false)
        #expect(await capture.stop() == nil)
        #expect(source.stops == 1)
    }

    @Test func releaseFailureReachesStopAfterACancelledReader() async throws {
        source.onStop = { throw FakeSource.Refused() }
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        let reader = Task { await collect(stream) }
        reader.cancel()
        _ = await reader.value
        #expect(await capture.stop()?.sessionReleaseError == .sessionReleaseFailed(refused))
    }

    @Test func aRefusedStartAlsoDiscardsTheEarlierSummary() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        let reader = Task { await collect(stream) }
        reader.cancel()
        _ = await reader.value
        while source.stops == 0 { try await Task.sleep(for: .milliseconds(5)) }
        source.access = { false }
        await #expect(throws: CaptureError.microphonePermissionDenied) { try await capture.start() }
        #expect(await capture.stop() == nil)
    }

    @Test func releaseFailureReachesAFailedStart() async {
        source.onStart = { _ in throw FakeSource.Refused() }
        source.onStop = { throw FakeSource.Refused() }
        let capture = StreamingCapture(source: source)
        await #expect(throws: CaptureError.startFailed(refused, sessionRelease: refused)) { try await capture.start() }
    }

    @Test func releaseFailureIsSentBeforeFailed() async throws {
        source.onStop = { throw FakeSource.Refused() }
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send(.mediaServicesReset)
        #expect(await collect(stream) == [.sessionReleaseFailed(refused), .failed(.mediaServicesReset)])
    }

    @Test func cancelDuringThePermissionPromptPreventsCapture() async {
        let capture = StreamingCapture(source: source)
        // The user allows access, but only after the caller has given up.
        source.access = {
            while !Task.isCancelled { await Task.yield() }
            return true
        }
        let starting = Task { _ = try await capture.start() }
        starting.cancel()
        await #expect(throws: CancellationError.self) { try await starting.value }
        #expect(source.starts == 0)
    }

    @Test func everyInterruptionIsReported() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send(.interruptionBegan)
        source.send(.interruptionEnded(shouldResume: false))
        source.send(.interruptionBegan)
        await capture.stop()
        #expect(await collect(stream) == [
            .interruptionBegan, .interruptionEnded(shouldResume: false), .interruptionBegan, stopped(0, 0, tail: false)
        ])
    }

    @Test func stopWhileInterruptedReportsAnIncompleteTail() async throws {
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send([1])
        source.send(.interruptionBegan)
        await capture.stop()
        #expect(await collect(stream) == [chunk(0, 0, [1]), .interruptionBegan, stopped(1, 1, tail: false)])
    }

    @Test(arguments: [true, false])
    func inputLostDuringStopReportsAnIncompleteTail(interrupted: Bool) async throws {
        source.onDrain = { source, done in
            source.send(interrupted ? .interruptionBegan : .configurationChanged)
            done(true)
        }
        let capture = StreamingCapture(source: source)
        let stream = try await capture.start()
        source.send([1])
        await capture.stop()
        let lost: [CaptureEvent] = interrupted ? [.interruptionBegan] : []
        #expect(await collect(stream) == [chunk(0, 0, [1])] + lost + [stopped(1, 1, tail: false)])
        #expect(source.restarts == 0)
    }

    @Test func releasingTheCaptureReleasesTheMicrophone() async throws {
        var capture: StreamingCapture? = StreamingCapture(source: source)
        let stream = try #require(try await capture?.start())
        capture = nil
        #expect(await collect(stream) == [])
        #expect(source.stops == 1)
    }

    /// Races the drop against the callback, so a regression fails with high probability, not always.
    @Test func droppingTheCaptureNeverTearsDownOnTheCallbackThread() async throws {
        let label = "fake audio callback"
        let audio = DispatchQueue(label: label)
        let teardownsOnCallback = OSAllocatedUnfairLock(initialState: 0)
        source.onStop = {
            if String(cString: __dispatch_queue_get_label(nil)) == label { teardownsOnCallback.withLock { $0 += 1 } }
        }
        for _ in 0..<500 {
            var capture: StreamingCapture? = StreamingCapture(source: source)
            let stream = try #require(try await capture?.start())
            audio.async { [source] in for _ in 0..<200 { source.send(.routeChanged(.unknown)) } }
            capture = nil
            // The stream finishes only after the teardown.
            _ = await collect(stream)
        }
        #expect(source.stops == 500)
        #expect(teardownsOnCallback.withLock { $0 } == 0)
    }

    /// A PCM buffer in a layout the converter refuses: more channels than it has a layout for.
    private func unconvertibleBuffer() -> AVAudioPCMBuffer {
        let layout = AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_DiscreteInOrder | 9)!
        let format = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 1, interleaved: false, channelLayout: layout)
        let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 16)!
        buffer.frameLength = 16
        return buffer
    }
}
