import AVFAudio
import Foundation
import XCTest
@testable import TrustyDesktop

private final class SignedSpeechFixture: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let valid = request.url?.path == "/api/speech" && request.httpMethod == "POST"
            && request.value(forHTTPHeaderField: "X-TA-Signature") != nil
        let response = HTTPURLResponse(url: request.url!, statusCode: valid ? 200 : 401,
                                       httpVersion: "HTTP/1.1", headerFields: ["Content-Type": "application/x-ndjson"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        let frames = valid ? ["{\"audio\":\"AAABAA==\"}", "{\"done\":true}"] : ["{\"error\":\"Unsigned\"}"]
        for frame in frames { client?.urlProtocol(self, didLoad: Data((frame + "\n").utf8)) }
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

@MainActor private final class TestAudioOutput: ReplyAudioOutput {
    var buffers: [Data] = []
    var completions: [@MainActor @Sendable () -> Void] = []
    var stopped = false
    func enqueue(_ data: Data, played: @escaping @MainActor @Sendable () -> Void) {
        buffers.append(data)
        completions.append(played)
    }
    func stop() { stopped = true }
}

@MainActor final class ReplySpeechTests: XCTestCase {
    func testDelayedPlaybackWaveformIsRemovedButIndependentInputSurvives() throws {
        let format = try XCTUnwrap(AVAudioFormat(standardFormatWithSampleRate: 4000, channels: 1))
        var seed: UInt64 = 5
        func noise() -> Float {
            seed = seed &* 6364136223846793005 &+ 1
            return Float(Int(seed >> 48) - 32768) / 32768
        }
        let rendered = (0..<640).map { _ in noise() }
        let echo = rendered[120..<280].map { -0.08 * $0 }
        let independent = (0..<160).map { _ in noise() * 0.3 }
        for (input, expected) in [(echo, Array(repeating: Float(0), count: 160)), (independent, independent)] {
            let frame = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 160))
            frame.frameLength = 160
            let samples = try XCTUnwrap(frame.floatChannelData?[0])
            samples.update(from: input, count: input.count)
            PlaybackEchoReference.attenuate(frame, reference: rendered)
            XCTAssertEqual(Array(UnsafeBufferPointer(start: samples, count: input.count)), expected)
        }
    }

    func testAwakeConversationIsReadyAsSoonAsLastBufferPlays() async throws {
        let output = TestAudioOutput()
        let speech = ReplySpeech { output }
        let microphone = DesktopDictation()
        speech.dialogueMicrophone = microphone
        speech.toggle("reply", text: "Two buffers.") { _, receive in
            try await receive(Data([0, 0]))
            try await receive(Data([0, 0]))
        }
        for _ in 0..<100 where output.completions.count < 2 { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(output.completions.count, 2)
        try XCTUnwrap(output.completions.first)()
        try await Task.sleep(for: .milliseconds(700))
        XCTAssertEqual(speech.activeID, "reply")
        try XCTUnwrap(output.completions.last)()
        XCTAssertNil(speech.activeID)
    }

    func testLateEchoIsFilteredAfterPlaybackWithoutLosingInterruption() async throws {
        let output = TestAudioOutput()
        let speech = ReplySpeech { output }
        speech.progress("a", text: "The earlier train leaves at **8** today.", final: true) { _, receive in
            try await receive(Data([0, 0]))
        }
        for _ in 0..<100 where output.completions.isEmpty { try await Task.sleep(for: .milliseconds(5)) }
        try XCTUnwrap(output.completions.first)()
        XCTAssertNil(speech.activeID)
        let echo = speech.echoReference()
        XCTAssertFalse(echo.isEmpty)
        XCTAssertEqual(WakeUtterance.excludingEcho("the early train leaves at eight today", playback: echo), "")
        XCTAssertEqual(WakeUtterance.excludingEcho("the early train leaves at eight today wait use the bus", playback: echo), "wait use the bus")
        XCTAssertEqual(WakeUtterance.excludingEcho("actually use the bus train leaves at eight today", playback: echo), "actually use the bus")
        XCTAssertEqual(WakeUtterance.excludingEcho("the earlier train leaves at 8 to 8", playback: echo), "")
        XCTAssertEqual(WakeUtterance.excludingEcho("the earlier train leaves at 8 to 8 use the bus instead", playback: echo), "use the bus instead")
        XCTAssertEqual(WakeUtterance.excludingEcho("the earlier train leaves at 8 to nine instead", playback: echo), "to nine instead")
        XCTAssertEqual(speech.echoReference(at: .now + .seconds(3)), "")
    }

    func testIncrementalPlaybackPausesAndDiscardsSupersededTail() async throws {
        let output = TestAudioOutput()
        let speech = ReplySpeech { output }
        let stream: ReplySpeech.Stream = { text, receive in try await receive(Data(text.utf8)) }
        speech.progress("a", text: "One", final: false, stream: stream)
        XCTAssertNil(speech.activeID)
        speech.setPaused(true)
        speech.progress("a", text: "One. Two", final: false, stream: stream)
        XCTAssertTrue(speech.paused)
        for _ in 0..<100 where output.buffers.isEmpty { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(output.buffers.map { String(decoding: $0, as: UTF8.self) }, ["One."])
        speech.abandonProgress("a")
        speech.progress("a", text: "One. Two.", final: true, stream: stream)
        XCTAssertNil(speech.activeID)
        speech.progress("b", text: "Revised.", final: true, stream: stream)
        for _ in 0..<100 where output.buffers.count < 2 { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(output.buffers.map { String(decoding: $0, as: UTF8.self) }, ["One.", "Revised."])
    }

    func testProgressFlushesRemainderInOrderOnlyOnce() async throws {
        let output = TestAudioOutput()
        let speech = ReplySpeech { output }
        let stream: ReplySpeech.Stream = { text, receive in try await receive(Data(text.utf8)) }
        speech.progress("a", text: "First! Sec", final: false, stream: stream)
        speech.progress("a", text: "First! Second", final: false, stream: stream)
        speech.progress("a", text: "First! Second clause", final: true, stream: stream)
        for _ in 0..<100 where output.buffers.count < 2 { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(output.buffers.map { String(decoding: $0, as: UTF8.self) }, ["First!", "Second clause"])
        output.completions.forEach { $0() }
        XCTAssertNil(speech.activeID)
    }

    func testSecondPressDuringLoadCancelsTheRequest() async {
        let started = expectation(description: "Request opened")
        let cancelled = expectation(description: "Request cancelled")
        let speech = ReplySpeech { XCTFail("Audio should not start"); return TestAudioOutput() }
        let stream: ReplySpeech.Stream = { _, _ in
            started.fulfill()
            do { try await Task.sleep(for: .seconds(60)) }
            catch { cancelled.fulfill(); throw error }
        }
        speech.toggle("a", text: "One", stream: stream)
        await fulfillment(of: [started], timeout: 3)
        speech.toggle("a", text: "One", stream: stream)
        XCTAssertNil(speech.activeID)
        await fulfillment(of: [cancelled], timeout: 3)
        XCTAssertNil(speech.error)
    }

    func testSpeakerStreamsSignedAudioIntoPlayer() async throws {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [SignedSpeechFixture.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "fixture", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: config)
        defer { session.close() }
        let api = ChatAPI(session: session)
        let output = TestAudioOutput()
        let speech = ReplySpeech { output }
        speech.toggle("one", text: "A fixture sentence.") { text, receive in
            try await api.speak(text, receive: receive)
        }
        for _ in 0..<100 where output.buffers.isEmpty && speech.error == nil {
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTAssertNil(speech.error)
        XCTAssertEqual(output.buffers, [Data([0, 0, 1, 0])])
        output.completions.first?()
        for _ in 0..<100 where speech.activeID != nil { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertNil(speech.activeID)
    }

    func testNativeAudioFinishesAndRestoresSpeaker() async throws {
        let speech = ReplySpeech()
        speech.toggle("a", text: "One") { _, receive in
            // 150 ms of silence exercises the Mac audio device without speaking in the user's room.
            try await receive(Data(repeating: 0, count: 7200))
        }
        XCTAssertEqual(speech.activeID, "a")
        for _ in 0..<200 where speech.activeID != nil { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertNil(speech.error)
        XCTAssertNil(speech.activeID)
    }

    func testStopDuringPlaybackAndReplayFromCache() async throws {
        let output = TestAudioOutput()
        let speech = ReplySpeech { output }
        let stream: ReplySpeech.Stream = { _, receive in try await receive(Data([0, 0, 1, 0])) }
        speech.toggle("a", text: "One", stream: stream)
        for _ in 0..<100 where output.buffers.isEmpty { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(speech.activeID, "a")
        XCTAssertEqual(output.buffers.count, 1)
        speech.toggle("a", text: "One", stream: stream)
        XCTAssertTrue(output.stopped)
        XCTAssertNil(speech.activeID)
        speech.toggle("a", text: "One") { _, _ in XCTFail("Replay should use cached audio") }
        for _ in 0..<100 where output.completions.count < 2 { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(output.buffers.count, 2)
        output.completions.first?() // callback from the stopped generation
        XCTAssertEqual(speech.activeID, "a")
        output.completions.last?()
        await Task.yield()
        XCTAssertNil(speech.activeID)
    }
}
