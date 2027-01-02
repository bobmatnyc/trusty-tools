import XCTest
@testable import TrustyDesktop

/// #14631: when the memory of the speech model is given back, and when it is loaded again.
@MainActor final class ModelMemoryTests: XCTestCase {
    private var model: FakeSpeechModel!
    private var memory: ModelMemory!
    private var now = ContinuousClock.now

    override func setUp() async throws {
        model = FakeSpeechModel()
        memory = ModelMemory(model) { [unowned self] in now }
    }

    override func tearDown() async throws { model.finishAll() }

    func testHalfAnHourWithoutADictationReleasesTheModel() {
        memory.check(busy: false, active: false)
        now += .seconds(29 * 60)
        memory.check(busy: false, active: false)
        XCTAssertEqual(model.calls, [])
        now += .seconds(60)
        memory.check(busy: false, active: false)
        XCTAssertEqual(model.calls, ["release"])
        // Loaded again much later: the time begins again.
        now += .seconds(3600)
        memory.check(busy: false, active: false)
        memory.prepare()
        model.state = .ready
        now += .seconds(60)
        memory.check(busy: false, active: false)
        XCTAssertEqual(model.calls, ["release", "prepare"])
    }

    func testTheTimeCountsFromTheEndOfTheLastDictation() {
        memory.check(busy: false, active: false)
        now += .seconds(3600)
        memory.check(busy: true, active: false)
        now += .seconds(29 * 60)
        memory.check(busy: false, active: false)
        XCTAssertEqual(model.calls, [])
        now += .seconds(60)
        memory.check(busy: false, active: false)
        XCTAssertEqual(model.calls, ["release"])
    }

    func testTheActiveAppKeepsTheModelUntilMacOSNeedsTheMemory() {
        memory.check(busy: false, active: true)
        now += .seconds(3600)
        memory.check(busy: false, active: true)
        XCTAssertEqual(model.calls, [], "the next dictation uses the model")
        memory.pressed = true
        memory.check(busy: false, active: true)
        XCTAssertEqual(model.calls, ["release"])
        model.state = .ready
        memory.check(busy: false, active: false)
        XCTAssertEqual(model.calls, ["release", "release"], "idle, and another app is active")
    }

    func testLittleMemoryReleasesTheModelOnceAndAlsoWhileItLoads() {
        for state in [SpeechModelState.ready, .preparing] {
            model.state = state
            memory.pressed = true
            memory.check(busy: true, active: false)
            XCTAssertEqual(model.state, state, "a dictation runs")
            memory.check(busy: false, active: false)
            XCTAssertEqual(model.state, .released)
            model.state = .ready
            memory.check(busy: false, active: false)
            XCTAssertEqual(model.state, .ready, "one request releases it once")
        }
    }

    func testTheActiveAppLoadsAReleasedModelAndDownloadsNothing() {
        for state in [SpeechModelState.unknown, .notDownloaded, .damaged, .ready, .failed("Not loaded.", downloaded: true)] {
            model.state = state
            memory.prepare()
        }
        XCTAssertEqual(model.calls, [])
        model.state = .released
        memory.prepare()
        XCTAssertEqual(model.calls, ["prepare"])
    }

    func testADictationLoadsAReleasedModelAndUsesAppleMeanwhile() {
        model.state = .released
        let mic = DesktopDictation(model: model)
        mic.beginMessage { _ in }
        XCTAssertEqual(model.calls, ["prepare"])
        XCTAssertEqual(mic.speechEngine, .apple(reason: "Sample model is still being prepared."))
        mic.cancel()
    }

    func testTheGateReleasesTheModelOnlyWhenNoConversationDictates() async throws {
        let gate = SessionGate(model: model, cache: { _, _ in preconditionFailure("no owner here") })
        let key = ThreadKey(assistant: "sample", thread: "one")
        let mic = FedDictation(model: model)
        model.answer = nil
        mic.toggle { _ in }
        gate.dictations.keep(mic, for: key, shown: true)
        try mic.hearVoice()
        gate.modelMemory?.pressed = true
        gate.checkModel()
        XCTAssertEqual(model.calls, [], "it records")
        mic.finishManualInput()
        gate.dictations.keep(mic, for: key, shown: false)
        for _ in 0..<300 where model.heard.isEmpty { try await Task.sleep(for: .milliseconds(10)) }
        gate.checkModel()
        XCTAssertEqual(model.calls, [], "it recognizes in a closed conversation")
        model.finish("spoken words")
        for _ in 0..<300 where mic.active { try await Task.sleep(for: .milliseconds(10)) }
        gate.checkModel()
        XCTAssertEqual(model.calls, ["release"])
        gate.appIsActive()
        XCTAssertEqual(model.calls, ["release", "prepare"])
    }

    /// Reads the source: the running app calls both.
    func testTheAppChecksTheMemoryAndLoadsWhenItIsActive() throws {
        let file = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appending(path: "Sources/TrustyDesktop/NativeSession.swift")
        let text = try String(contentsOf: file, encoding: .utf8)
        XCTAssertTrue(text.contains("gate.checkExpiry()\n                gate.checkModel()"))
        XCTAssertTrue(text.contains("active: NSApplication.shared.isActive)"))
        XCTAssertTrue(text.contains("NSApplication.didBecomeActiveNotification)) { _ in gate.appIsActive() }"))
    }
}
