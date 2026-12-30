import Foundation
import LocalSpeech
import LocalSpeechFakes
import Testing

/// Waits for `done`, at most ten seconds of real time: a busy Mac may be slow, but a test must end.
func eventually(isolation: isolated (any Actor)? = #isolation, _ done: () async -> Bool) async {
    let end = ContinuousClock.now + .seconds(10)
    while await !done(), .now < end { try? await Task.sleep(for: .milliseconds(1)) }
}

/// An error of the host, and what the app says.
struct HostFault: Sendable {
    let error: any Error
    let reason: ModelFailure.Reason
    let code: Int

    private static let fullDisk = NSError(domain: NSPOSIXErrorDomain, code: 28)
    static let all = [
        HostFault(error: URLError(.notConnectedToInternet), reason: .noNetwork, code: -1009),
        HostFault(error: URLError(.timedOut), reason: .noNetwork, code: -1001),
        HostFault(error: CocoaError(.fileWriteOutOfSpace), reason: .noSpace, code: 640),
        HostFault(error: fullDisk, reason: .noSpace, code: 28),
        HostFault(error: URLError(.cannotWriteToFile, userInfo: [NSUnderlyingErrorKey: fullDisk]), reason: .noSpace, code: -3003),
        HostFault(error: URLError(.badServerResponse), reason: .other, code: -1011)
    ]
}

@MainActor struct ModelEngineTests {
    /// Kept for the whole test: its end deletes the files.
    let model = TemporaryModel()
    let recognizer = FakeRecognizer()
    let engine: ModelEngine
    static let size: Int64 = 3_000_002
    static let sound = [Float](repeating: 0.1, count: 16_000)

    init() { engine = ModelEngine(store: model.store, recognizer: recognizer) }

    private func loaded() async throws {
        try await model.store.download { _ in }
        try await engine.prepare()
        #expect(engine.state == .ready)
    }

    /// A download that hangs at its second file.
    private func hangingDownload() async -> Task<Void, any Error> {
        await model.host.setHangs(at: "vocab.json")
        let download = Task { try await engine.download() }
        await eventually { if case .downloading(let done) = engine.state { done > 0.9 } else { false } }
        // The progress comes before the check of the first file, and only then the second one is asked for.
        await eventually { await model.host.urls.count == 2 }
        return download
    }

    // MARK: Looking

    @Test func nothingStartsByItself() async throws {
        #expect(engine.state == .unknown)
        await engine.refresh()
        #expect(engine.state == .notDownloaded(bytes: Self.size))
        try await model.store.download { _ in }
        let files = await model.host.urls.count
        await engine.refresh()
        #expect(engine.state == .downloaded)
        #expect(await model.host.urls.count == files)
        #expect(recognizer.loads == 0)
    }

    // MARK: Download

    @Test func aDownloadShowsItsProgressAndIsNotStartedTwice() async throws {
        let download = await hangingDownload()
        guard case .downloading(let done) = engine.state else { Issue.record("no progress"); return }
        #expect(done > 0.9 && done < 1)
        try await engine.download()
        await engine.refresh()
        #expect(engine.state == .downloading(done))
        #expect(await model.host.urls.count == 2)
        // There is nothing to load yet, and saying so does not stop the download.
        await #expect(throws: ModelProblem.missing) { try await engine.prepare() }
        #expect(engine.state == .downloading(done))
        download.cancel()
        _ = await download.result
    }

    @Test func aDownloadEndsWithTheModelAndIsNotRepeated() async throws {
        try await engine.download()
        #expect(engine.state == .downloaded)
        #expect(model.names == ["model-1"])
        try await engine.download()
        #expect(engine.state == .downloaded)
        #expect(await model.host.urls.count == 2)
        #expect(recognizer.loads == 0)
    }

    @Test(arguments: [true, false]) func aCancelledDownloadLeavesNothingAndCanBeRepeated(byTheButton: Bool) async throws {
        let download = await hangingDownload()
        if byTheButton {
            engine.cancelDownload()
            #expect(engine.state == .notDownloaded(bytes: Self.size))
        } else {
            download.cancel()
        }
        await #expect(throws: CancellationError.self) { try await download.value }
        #expect(engine.state == .notDownloaded(bytes: Self.size))
        await eventually { model.names.isEmpty }
        #expect(model.names.isEmpty)
        await model.host.setHangs(at: "no file")
        try await engine.download()
        #expect(engine.state == .downloaded)
    }

    @Test(arguments: HostFault.all) func aFailedDownloadSaysWhyAndCanBeRepeated(fault: HostFault) async throws {
        await model.host.setFailure(fault.error)
        let failure = ModelFailure(step: .download, reason: fault.reason, code: fault.code)
        await #expect(throws: failure) { try await engine.download() }
        #expect(engine.state == .failed(failure))
        #expect((failure as NSError).code == fault.code, "a log gets the first code")
        #expect(model.names.isEmpty)
        await model.host.setFailure(nil)
        try await engine.download()
        #expect(engine.state == .downloaded)
    }

    @Test func aWrongFileFromTheHostIsDamage() async throws {
        await model.host.set("vocab.json", Data("[]".utf8))
        await #expect(throws: ModelProblem.damaged) { try await engine.download() }
        #expect(engine.state == .damaged(bytes: Self.size))
        #expect(model.names.isEmpty)
    }

    // MARK: Loading

    @Test func aDamagedModelIsNeverLoadedAndCanBeFetchedAgain() async throws {
        try await model.store.download { _ in }
        try model.damageWeights()
        await #expect(throws: ModelProblem.damaged) { try await engine.prepare() }
        #expect(engine.state == .damaged(bytes: Self.size))
        #expect(recognizer.loads == 0)
        try await engine.download()
        try await engine.prepare()
        #expect(engine.state == .ready)
    }

    /// Its folder stays, but it does not count as a model.
    @Test func aDamagedModelThatCannotBeDeletedIsNotTakenAsGood() async throws {
        try await model.store.download { _ in }
        try model.damageWeights()
        let files = FileManager.default
        try files.setAttributes([.posixPermissions: 0o500], ofItemAtPath: model.directory.path)
        defer { try? files.setAttributes([.posixPermissions: 0o700], ofItemAtPath: model.directory.path) }
        await #expect(throws: ModelProblem.damaged) { try await engine.prepare() }
        #expect(model.names == ["model-1"])
        await #expect(throws: ModelFailure.self) { try await engine.download() }
        #expect(engine.state != .downloaded)
        await engine.refresh()
        #expect(engine.state == .notDownloaded(bytes: Self.size))
        try files.setAttributes([.posixPermissions: 0o700], ofItemAtPath: model.directory.path)
        try await engine.download()
        try await engine.prepare()
        #expect(engine.state == .ready)
    }

    @Test func withoutFilesThereIsNothingToLoad() async throws {
        await #expect(throws: ModelProblem.missing) { try await engine.prepare() }
        #expect(engine.state == .notDownloaded(bytes: Self.size))
        #expect(recognizer.loads == 0)
    }

    @Test func aSecondPrepareWaitsForTheFirst() async throws {
        try await model.store.download { _ in }
        recognizer.loadHangs = true
        let first = Task { try await engine.prepare() }, second = Task { try await engine.prepare() }
        await eventually { recognizer.isHanging }
        await engine.refresh()
        #expect(engine.state == .preparing)
        recognizer.release()
        try await first.value
        try await second.value
        #expect(engine.state == .ready)
        #expect(recognizer.loads == 1)
        try await engine.prepare()
        #expect(recognizer.loads == 1)
    }

    /// Core ML cannot be stopped, so the memory comes back when the load ends.
    @Test func aReleaseDuringTheLoadGivesTheMemoryBack() async throws {
        try await model.store.download { _ in }
        recognizer.loadHangs = true
        let load = Task { try await engine.prepare() }
        await eventually { recognizer.isHanging }
        engine.release()
        #expect(engine.state == .downloaded)
        recognizer.release()
        await #expect(throws: CancellationError.self) { try await load.value }
        #expect(!recognizer.isLoaded)
        #expect(engine.state == .downloaded)
        try await engine.prepare()
        #expect(recognizer.isLoaded && engine.state == .ready)
    }

    @Test func aPrepareAfterTheReleaseKeepsTheModel() async throws {
        try await model.store.download { _ in }
        recognizer.loadHangs = true
        let first = Task { try await engine.prepare() }
        await eventually { recognizer.isHanging }
        engine.release()
        let second = Task { try await engine.prepare() }
        await eventually { engine.state == .preparing }
        recognizer.release()
        try await second.value
        _ = await first.result
        #expect(recognizer.isLoaded && engine.state == .ready)
    }

    @Test func aFailedLoadIsSaidAndCanBeRepeated() async throws {
        try await model.store.download { _ in }
        recognizer.loadFails = true
        let failure = ModelFailure(step: .prepare, reason: .other, code: (FakeFault() as NSError).code)
        await #expect(throws: failure) { try await engine.prepare() }
        #expect(engine.state == .failed(failure))
        recognizer.loadFails = false
        try await engine.prepare()
        #expect(engine.state == .ready)
    }

    // MARK: Leaving

    @Test func aReleaseKeepsTheFiles() async throws {
        try await loaded()
        engine.release()
        #expect(engine.state == .downloaded)
        await eventually { !recognizer.isLoaded }
        #expect(!recognizer.isLoaded)
        #expect(model.names == ["model-1"])
        await #expect(throws: TranscriptionError.notReady) { try await engine.transcribe(Self.sound) }
    }

    @Test func aRemovalTakesTheMemoryAndTheFiles() async throws {
        try await loaded()
        try await engine.remove()
        #expect(engine.state == .notDownloaded(bytes: Self.size))
        #expect(!recognizer.isLoaded)
        #expect(!FileManager.default.fileExists(atPath: model.directory.path))
    }

    /// The removal waits for the transcription. A load in between would end without its files.
    @Test func aPrepareDuringARemovalIsRefused() async throws {
        try await loaded()
        recognizer.textHangs = true
        let work = Task { try await engine.transcribe(Self.sound) }
        await eventually { recognizer.isHanging }
        let removal = Task { try await engine.remove() }
        await eventually { engine.state == .downloaded }
        let load = Task { try await engine.prepare() }
        try await Task.sleep(for: .milliseconds(100))
        #expect(engine.state == .downloaded)
        recognizer.release()
        try await removal.value
        await #expect(throws: ModelProblem.missing) { try await load.value }
        _ = await work.result
        #expect(engine.state == .notDownloaded(bytes: Self.size))
        #expect(!recognizer.isLoaded && recognizer.loads == 1)
    }

    @Test func aFailedRemovalIsSaid() async throws {
        try await model.store.download { _ in }
        let files = FileManager.default
        try files.setAttributes([.posixPermissions: 0o500], ofItemAtPath: model.directory.path)
        defer { try? files.setAttributes([.posixPermissions: 0o700], ofItemAtPath: model.directory.path) }
        await #expect(throws: ModelFailure.self) { try await engine.remove() }
        guard case .failed(let failure) = engine.state else { Issue.record("nothing is said"); return }
        #expect(failure.step == .remove)
        #expect(model.names == ["model-1"])
    }

    // MARK: Sound

    @Test func onlyALoadedModelHears() async throws {
        await #expect(throws: TranscriptionError.notReady) { try await engine.transcribe(Self.sound) }
        try await loaded()
        #expect(try await engine.transcribe(Self.sound) == "late words")
        #expect(recognizer.heard == [Self.sound], "the first sample too")
    }

    @Test func aShortSoundIsFilledUpAndNoSoundIsNoText() async throws {
        try await loaded()
        #expect(try await engine.transcribe([]) == "")
        #expect(recognizer.heard.isEmpty)
        _ = try await engine.transcribe([0.5, 0.5])
        #expect(recognizer.heard == [[0.5, 0.5] + [Float](repeating: 0, count: 4_798)])
    }

    @Test func aSecondTranscriptionWaits() async throws {
        try await loaded()
        recognizer.textHangs = true
        let first = Task { try await engine.transcribe(Self.sound) }
        await eventually { recognizer.isHanging }
        let second = Task { try await engine.transcribe([0.5]) }
        try await Task.sleep(for: .milliseconds(100))
        #expect(recognizer.heard.count == 1)
        recognizer.release()
        #expect(try await first.value == "late words")
        #expect(try await second.value == "late words")
        #expect(recognizer.heard.count == 2)
    }

    @Test func aCancelledTranscriptionEndsAtOnceAndTheReleaseWaits() async throws {
        try await loaded()
        recognizer.textHangs = true
        let work = Task { try await engine.transcribe(Self.sound) }
        await eventually { recognizer.isHanging }
        work.cancel()
        await #expect(throws: CancellationError.self) { try await work.value }
        #expect(recognizer.isHanging, "the model still computes")
        #expect(engine.state == .ready)
        engine.release()
        try await Task.sleep(for: .milliseconds(100))
        #expect(recognizer.isLoaded)
        recognizer.release()
        await eventually { !recognizer.isLoaded }
        #expect(!recognizer.isLoaded)
    }

    @Test func aFailedTranscriptionIsNoEmptyText() async throws {
        try await loaded()
        recognizer.fails = true
        let code = (FakeFault() as NSError).code
        await #expect(throws: TranscriptionError.failed(code: code)) { try await engine.transcribe(Self.sound) }
        recognizer.fails = false
        #expect(try await engine.transcribe(Self.sound) == "late words")
    }
}
