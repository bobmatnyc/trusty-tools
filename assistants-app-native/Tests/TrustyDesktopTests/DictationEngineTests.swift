import AVFoundation
import SwiftUI
import XCTest
@testable import TrustyDesktop

@MainActor final class DictationEngineTests: XCTestCase {
    func testTheModelIsChosenOnlyWhenItIsReadyAndTheReasonIsPlain() {
        let model = FakeSpeechModel()
        XCTAssertEqual(DictationEngine.choose(for: model), .model("Sample model"))
        XCTAssertEqual(DictationEngine.choose(for: model).notice, "Dictating with Sample model.")
        let cases: [(SpeechModelState, String)] = [
            (.notDownloaded, "Sample model is not downloaded yet. You can download it in Settings."),
            (.downloading(0.42), "Sample model is still downloading (42 %)."),
            (.released, "Sample model is not in memory right now. It loads when you dictate."),
            (.preparing, "Sample model is still being prepared."),
            (.damaged, "Sample model is damaged. Download it again in Settings."),
            (.unknown, "Sample model is still being checked."),
            (.failed("The disk is full.", downloaded: false), "Sample model does not work: The disk is full.")
        ]
        for (state, reason) in cases {
            model.state = state
            let engine = DictationEngine.choose(for: model)
            XCTAssertEqual(engine, .apple(reason: reason))
            XCTAssertEqual(engine.notice, "Using Apple speech recognition. " + reason)
        }
    }

    func testTheButtonNamesTheEngine() {
        let model = FakeSpeechModel()
        let mic = DesktopDictation(model: model)
        XCTAssertEqual(mic.buttonHelp, "Dictate into the message box (Sample model)")
        XCTAssertEqual(mic.buttonLabel, mic.buttonHelp)
        model.state = .preparing
        XCTAssertEqual(mic.buttonLabel, "Dictate into the message box (Apple speech recognition)")
        mic.beginMessage { _ in }
        XCTAssertEqual(mic.buttonHelp, "Finish dictation (Apple speech recognition)")
        XCTAssertEqual(mic.buttonLabel, "Starting microphone, press to cancel (Apple speech recognition)")
        mic.cancel()
    }

    /// A test run is not the app, so it has no model.
    func testWithoutAModelNothingNewShows() {
        XCTAssertNil(SpeechModels.builtIn)
        let mic = DesktopDictation()
        XCTAssertEqual(mic.speechEngine, .apple(reason: nil))
        XCTAssertEqual(mic.buttonLabel, "Dictate into the message box")
        mic.beginMessage { _ in }
        XCTAssertNil(mic.caption)
        XCTAssertEqual(mic.buttonHelp, "Finish dictation")
        XCTAssertEqual(mic.buttonLabel, "Starting microphone, press to cancel")
        mic.cancel()
        let size = NSHostingView(rootView: VStack(spacing: 0) { DictationSettings(model: nil) }).fittingSize
        XCTAssertEqual(size.height, 0)
    }

    func testTheLogLineNamesOnlyTheEngine() {
        XCTAssertEqual(DictationEngine.model("Sample model").logLine, "dictation engine=model")
        XCTAssertEqual(DictationEngine.apple(reason: "Private reason").logLine, "dictation engine=apple")
    }

    func testTheSettingsOfferTheStepThatFitsTheState() {
        let size = Int64(460_000_000).formatted(.byteCount(style: .file))
        let cases: [(SpeechModelState, DictationSettings.Step)] = [
            (.notDownloaded, .download("Download (\(size))")), (.damaged, .download("Download again (\(size))")),
            (.failed("Offline.", downloaded: false), .download("Try again (\(size))")),
            (.failed("Not loaded.", downloaded: true), .prepare("Try again")), (.unknown, .nothing),
            (.downloading(0.5), .cancel(part: 0.5, "50 % of \(size)")),
            (.preparing, .wait), (.released, .nothing), (.ready, .nothing)
        ]
        for (state, step) in cases { XCTAssertEqual(DictationSettings.Step(state, bytes: 460_000_000), step) }
        let model = FakeSpeechModel()
        model.state = .notDownloaded
        let view = NSHostingView(rootView: Form { DictationSettings(model: model) }.formStyle(.grouped).frame(width: 600))
        view.layoutSubtreeIfNeeded()
        XCTAssertGreaterThan(view.fittingSize.height, 60)
        XCTAssertEqual(model.calls, [], "nothing downloads by itself")
    }

    func testSilenceEndsARecordingOnlyAfterAVoice() {
        let start = ContinuousClock.now
        func at(_ ms: Int) -> ContinuousClock.Instant { start + .milliseconds(ms) }
        var quiet = SilenceStop(), click = SilenceStop(), voice = SilenceStop()
        XCTAssertFalse(quiet.ended(voice: nil, now: at(60_000)))
        XCTAssertFalse(click.ended(voice: at(0), now: at(0)))
        XCTAssertFalse(click.ended(voice: at(0), now: at(60_000)), "a click is no voice")
        for ms in stride(from: 0, through: 200, by: 50) { XCTAssertFalse(voice.ended(voice: at(ms), now: at(ms))) }
        XCTAssertFalse(voice.ended(voice: at(200), now: at(1500)))
        XCTAssertTrue(voice.ended(voice: at(200), now: at(1550)))
    }

    /// Reads the sources: no tone is played, and dictation has no way to send.
    func testNoSourcePlaysASystemSoundAndDictationCannotSend() throws {
        let folder = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appending(path: "Sources/TrustyDesktop")
        let names = try FileManager.default.contentsOfDirectory(atPath: folder.path).filter { $0.hasSuffix(".swift") }
        XCTAssertTrue(names.contains("DesktopDictation.swift"))
        // The two places that keep a running recognition with its conversation, also through a lock.
        for (name, wiring) in [("TrustyDesktop.swift", "dictation: dictations[thread.key] ??"),
                               ("TrustyDesktop.swift", "dictations.keep($0, for: thread.key, shown: $1)"),
                               ("NativeSession.swift", "dictations: gate.dictations")] {
            XCTAssertTrue(try String(contentsOf: folder.appending(path: name), encoding: .utf8).contains(wiring), wiring)
        }
        for name in names {
            let text = try String(contentsOf: folder.appending(path: name), encoding: .utf8)
            for sound in ["NSSound", "NSBeep", "AudioServicesPlay", "AVAudioPlayer("] {
                XCTAssertFalse(text.contains(sound), name + " uses " + sound)
            }
            guard ["DesktopDictation.swift", "ModelDictation.swift", "SampleCollector.swift", "AppleRecording.swift"].contains(name) else { continue }
            for path in ["ChatStore", "VoiceDelivery", "sendVoice"] { XCTAssertFalse(text.contains(path), name + " uses " + path) }
        }
    }
}

/// #14631: what the model gets of the captured sound.
@MainActor final class SampleCollectorTests: XCTestCase {
    private func buffer(_ samples: [Float], rate: Double, channels: UInt32 = 1) throws -> AVAudioPCMBuffer {
        try pcm(samples, XCTUnwrap(AVAudioFormat(standardFormatWithSampleRate: rate, channels: channels)))
    }

    /// Compares with the same tone made at 16 kHz.
    private func assertTone(_ samples: [Float], seconds: Double, line: UInt = #line) {
        let expected = tone(seconds: seconds, rate: 16_000)
        XCTAssertEqual(Double(samples.count), Double(expected.count), accuracy: 80, line: line)
        // Within about one sample; a lost buffer moves the tone much further. The edges ring a little.
        for part in [40..<400, 4000..<4400] where samples.count > part.upperBound {
            let error = zip(samples[part], expected[part]).map { abs($0 - $1) }.max() ?? 1
            XCTAssertLessThan(error, 0.12, "samples \(part)", line: line)
        }
    }

    func testOtherRatesBecome16kHzFromTheFirstSampleToTheLast() throws {
        for rate in [48_000.0, 44_100, 24_000] {
            let collector = SampleCollector(limit: .seconds(10))
            let sound = tone(seconds: 0.5, rate: rate)
            for start in stride(from: 0, to: sound.count, by: 1024) {
                collector.add(try buffer(Array(sound[start..<min(start + 1024, sound.count)]), rate: rate))
            }
            let (samples, complete) = collector.take()
            XCTAssertTrue(complete)
            assertTone(samples, seconds: 0.5)
        }
    }

    func testANewFormatKeepsWhatCameBefore() throws {
        let collector = SampleCollector(limit: .seconds(10))
        collector.add(try buffer(tone(seconds: 0.25, rate: 48_000), rate: 48_000))
        collector.add(try buffer(tone(seconds: 0.25, rate: 16_000), rate: 16_000))
        collector.add(try buffer(tone(seconds: 0.25, rate: 44_100), rate: 44_100))
        XCTAssertEqual(Double(collector.take().samples.count), 12_000, accuracy: 160)
    }

    /// The raw input of an interface with the microphone on its second channel.
    func testTheStrongestChannelReachesTheModelAsMono() async throws {
        let model = FakeSpeechModel()
        let mic = FedDictation(model: model)
        mic.format = try XCTUnwrap(AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2))
        let words = expectation(description: "recognized")
        mic.toggle { _ in words.fulfill() }
        try mic.hear(tone(seconds: 0.5, rate: 48_000))
        mic.finishManualInput()
        await fulfillment(of: [words], timeout: 3)
        assertTone(try XCTUnwrap(model.heard.first), seconds: 0.5)
    }

    func testTheLimitIsExactAndNothingIsKeptAfterwards() throws {
        let collector = SampleCollector(limit: .milliseconds(100))
        XCTAssertFalse(collector.isFull)
        for _ in 0..<3 { collector.add(try buffer(tone(seconds: 0.06, rate: 16_000), rate: 16_000)) }
        XCTAssertTrue(collector.isFull)
        XCTAssertEqual(collector.take().samples.count, 1600)
        collector.add(try buffer(tone(seconds: 0.06, rate: 16_000), rate: 16_000))
        XCTAssertEqual(collector.take().samples.count, 0)
    }
}
