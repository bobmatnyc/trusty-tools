import LocalSpeech
import LocalSpeechFakes
import SwiftUI
import XCTest
@testable import TrustyDesktop

/// #14631: the package's engine behind the app's dictation. No network, no model, no file.
@MainActor final class LocalSpeechModelTests: XCTestCase {
    private var engine: FakeSpeechEngine!
    private var model: LocalSpeechModel!

    override func setUp() async throws {
        engine = FakeSpeechEngine(state: .unknown)
        model = LocalSpeechModel(engine: engine)
    }

    private func until(_ what: String, line: UInt = #line, _ ready: () -> Bool) async throws {
        for _ in 0..<300 where !ready() { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertTrue(ready(), what, line: line)
    }

    /// Long enough for a task that must not start anything.
    private func pause() async throws { try await Task.sleep(for: .milliseconds(60)) }

    private func step() -> DictationSettings.Step { .init(model.state, bytes: model.downloadBytes) }

    func testEachStateOfTheEngineHasItsText() {
        func failed(_ step: ModelFailure.Step, _ reason: ModelFailure.Reason) -> ModelState {
            .failed(ModelFailure(step: step, reason: reason, code: 5))
        }
        let cases: [(ModelState, String)] = [
            (.unknown, "Parakeet is still being checked."),
            (.notDownloaded(bytes: 1), "Parakeet is not downloaded yet. You can download it in Settings."),
            (.downloading(0.42), "Parakeet is still downloading (42 %)."),
            (.damaged(bytes: 1), "Parakeet is damaged. Download it again in Settings."),
            (.downloaded, "Parakeet is not in memory right now. It loads when you dictate."),
            (.preparing, "Parakeet is still being prepared."),
            (failed(.download, .noNetwork), "Parakeet does not work: The download needs the internet. Check the connection and try again in Settings."),
            (failed(.download, .noSpace), "Parakeet does not work: This Mac has not enough free space. Free some and try again in Settings."),
            (failed(.download, .other), "Parakeet does not work: The download failed (error 5). Try again in Settings."),
            (failed(.prepare, .other), "Parakeet does not work: It could not be loaded (error 5). Try again in Settings."),
            (failed(.remove, .other), "Parakeet does not work: Its files could not be deleted (error 5).")
        ]
        for (state, reason) in cases {
            engine.state = state
            XCTAssertEqual(DictationEngine.choose(for: model), .apple(reason: reason))
        }
        engine.state = .ready
        XCTAssertEqual(DictationEngine.choose(for: model).notice, "Dictating with Parakeet.")
    }

    func testTheStartLooksAndLoadsWhatIsHereAndDownloadsNothing() async throws {
        model.prepare()
        try await pause()
        XCTAssertEqual(engine.prepares, 0, "nobody has looked yet")
        model.start()
        try await until("there is no model") { model.state == .notDownloaded }
        model.prepare()
        try await pause()
        XCTAssertEqual([engine.refreshes, engine.prepares, engine.downloads], [1, 0, 0])
        engine.state = .downloaded
        model.start()
        try await until("a model that is here is loaded") { model.state == .ready }
        XCTAssertEqual([engine.refreshes, engine.prepares, engine.downloads], [2, 1, 0])
    }

    func testOneClickDownloadsAndLoads() async throws {
        engine.state = .notDownloaded(bytes: 1)
        model.download()
        try await until("ready") { model.state == .ready }
        XCTAssertEqual([engine.downloads, engine.prepares], [1, 1])
    }

    func testACancelledOrFailedDownloadLoadsNothing() async throws {
        engine.state = .notDownloaded(bytes: 1)
        engine.hangs = true
        model.download()
        try await until("it runs") { model.state == .downloading(0.5) }
        model.prepare()
        model.cancelDownload()
        XCTAssertEqual(model.state, .notDownloaded)
        engine.letGo()
        try await pause()
        engine.error = ModelFailure(step: .download, reason: .noNetwork, code: 1)
        model.download()
        try await until("it fails") { if case .failed(_, downloaded: false) = model.state { true } else { false } }
        try await pause()
        XCTAssertEqual([engine.downloads, engine.prepares], [2, 0])
        XCTAssertEqual(step(), .download("Try again (\(model.downloadBytes.formatted(.byteCount(style: .file))))"))
    }

    func testTryAgainAfterAFailedLoadDoesNotDownload() async throws {
        engine.state = .downloaded
        engine.error = ModelFailure(step: .prepare, reason: .other, code: 5)
        model.prepare()
        try await until("it fails") { step() == .prepare("Try again") }
        model.prepare() // The button.
        try await until("ready") { model.state == .ready }
        XCTAssertEqual([engine.downloads, engine.prepares], [0, 2])
    }

    func testMissingFilesLeadBackToTheDownload() async throws {
        engine.state = .downloaded
        engine.error = ModelProblem.missing
        model.prepare()
        try await until("not downloaded") { model.state == .notDownloaded }
        XCTAssertEqual(step(), .download("Download (\(model.downloadBytes.formatted(.byteCount(style: .file))))"))
        XCTAssertEqual(engine.downloads, 0)
    }

    func testTheFirstSampleReachesTheEngine() async throws {
        engine.state = .ready
        let mic = FedDictation(model: model)
        let words = expectation(description: "recognized")
        mic.toggle { text in
            XCTAssertEqual(text, "fake words")
            words.fulfill()
        }
        let spoken = (0..<4800).map { Float($0 % 97 + 1) / 200 }
        for start in stride(from: 0, to: spoken.count, by: 480) { try mic.hear(Array(spoken[start..<start + 480])) }
        mic.finishManualInput()
        await fulfillment(of: [words], timeout: 3)
        XCTAssertEqual(engine.heard, [spoken])
    }

    func testTheSettingsNameTheLanguageTheMakersAndTheSizeAndStartNothing() async throws {
        engine.state = .notDownloaded(bytes: 1)
        XCTAssertEqual(model.name, "Parakeet")
        XCTAssertEqual(model.downloadBytes, ParakeetModel.current.bytes)
        XCTAssertTrue(model.about.hasPrefix("English only. "))
        for word in ["NVIDIA", "Fluid Inference", "CC BY 4.0"] { XCTAssertTrue(model.about.contains(word), word) }
        let view = NSHostingView(rootView: Form { DictationSettings(model: model) }.formStyle(.grouped).frame(width: 600))
        view.layoutSubtreeIfNeeded()
        try await pause()
        XCTAssertEqual([engine.refreshes, engine.downloads, engine.prepares], [0, 0, 0])
    }

    func testOnlyTheAppHasAModelFolder() throws {
        XCTAssertNil(SpeechModels.folder(info: Bundle.main.infoDictionary), "a test run")
        XCTAssertNil(SpeechModels.folder(info: ["CFBundleIdentifier": "io.example.other"]))
        let folder = try XCTUnwrap(SpeechModels.folder(info: ["TAAppIDPrefix": "io.example", "CFBundleIdentifier": "io.example.app"]))
        XCTAssertTrue(folder.path.hasSuffix("/Application Support/io.example.app/Models"), folder.path)
    }

    /// Reads the sources: every license goes into the bundle, and the iPhone app has none of the package.
    func testTheBundleHasTheLicensesAndTheIPhoneAppHasNoModel() throws {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        func text(_ path: String) throws -> String { try String(contentsOf: root.appending(path: path), encoding: .utf8) }
        let copy = try XCTUnwrap(text("NativeSession/build-app.sh").split(separator: "\n").first { $0.hasPrefix("cp -L ") })
        let licenses = try FileManager.default.contentsOfDirectory(atPath: root.appending(path: "TrustyVoiceParakeet/Licenses").path)
        XCTAssertEqual(licenses.count, 4)
        for license in licenses {
            XCTAssertTrue(copy.contains(String(license.dropLast(".txt".count))), license)
            XCTAssertFalse(try text("TrustyVoiceParakeet/Licenses/" + license).isEmpty, license)
        }
        let project = try text("project.yml")
        XCTAssertFalse(project.contains("TrustyVoiceParakeet"))
        let shared = project.split(separator: " ").map { String($0).trimmingCharacters(in: .newlines) }
            .filter { $0.hasPrefix("Sources/TrustyDesktop/") }
        XCTAssertGreaterThan(shared.count, 30)
        for path in shared {
            let source = try text(path)
            for module in ["import LocalSpeech", "import TrustyVoiceParakeet"] { XCTAssertFalse(source.contains(module), path) }
        }
    }
}
