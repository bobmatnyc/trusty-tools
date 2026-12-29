import LocalSpeech
import LocalSpeechFakes
import Testing

/// The fake must do what the protocol says, or the tests of an app prove nothing.
@MainActor struct FakeSpeechEngineTests {
    @Test func itGoesThroughAllSteps() async throws {
        let engine = FakeSpeechEngine(state: .unknown, text: "hello")
        await engine.refresh()
        #expect(engine.state == .notDownloaded(bytes: ParakeetModel.current.bytes))
        try await engine.download()
        #expect(engine.state == .downloaded)
        try await engine.prepare()
        #expect(try await engine.transcribe([0.1, 0.2]) == "hello")
        #expect(engine.heard == [[0.1, 0.2]])
        engine.release()
        #expect(engine.state == .downloaded)
        await #expect(throws: TranscriptionError.notReady) { try await engine.transcribe([0.1]) }
        try await engine.remove()
        #expect(engine.state == .notDownloaded(bytes: ParakeetModel.current.bytes))
    }

    @Test func aHangingCallCanBeCancelledOrLetGo() async throws {
        let engine = FakeSpeechEngine(state: .notDownloaded(bytes: 1))
        engine.hangs = true
        let download = Task { try await engine.download() }
        await eventually { engine.state == .downloading(0.5) }
        engine.cancelDownload()
        await #expect(throws: CancellationError.self) { try await download.value }
        let second = Task { try await engine.download() }
        await eventually { engine.state == .downloading(0.5) }
        second.cancel()
        await #expect(throws: CancellationError.self) { try await second.value }
        #expect(engine.state == .notDownloaded(bytes: ParakeetModel.current.bytes))
        let load = Task { try await engine.prepare() }
        await eventually { engine.state == .preparing }
        engine.letGo()
        try await load.value
        #expect(engine.state == .ready)
        engine.hangs = true
        let work = Task { try await engine.transcribe([0.1]) }
        await eventually { engine.heard.count == 1 }
        work.cancel()
        await #expect(throws: CancellationError.self) { try await work.value }
    }

    @Test func anErrorIsThrownOnceAndShown() async throws {
        let engine = FakeSpeechEngine(state: .notDownloaded(bytes: 1))
        let failure = ModelFailure(step: .download, reason: .noNetwork, code: -1009)
        engine.error = failure
        await #expect(throws: failure) { try await engine.download() }
        #expect(engine.state == .failed(failure))
        try await engine.download()
        #expect(engine.state == .downloaded)
    }
}
