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

/// The server leaves out a passage between two others.
private final class SkippedSpeechFixture: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let response = HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: "HTTP/1.1",
                                       headerFields: ["Content-Type": "application/x-ndjson"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        for frame in ["{\"audio\":\"AAABAA==\"}", "{\"skipped\":1}", "{\"audio\":\"AQAAAA==\"}", "{\"done\":true}"] {
            client?.urlProtocol(self, didLoad: Data((frame + "\n").utf8))
        }
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

/// Speaks a part as its own text. A part in `failing` ends without audio, one in `breaking` after it,
/// one in `silent` times out, and `held` waits for `release`, also when it is cancelled, as a late network answer can.
@MainActor private final class TestSpeechSource {
    var failing: Set<String> = [], breaking: Set<String> = [], silent: Set<String> = [], held: String?
    private(set) var requests: [String] = []
    private var waiting: CheckedContinuation<Void, Never>?
    func release() { waiting?.resume(); waiting = nil }
    func speak(_ text: String, receive: @MainActor @Sendable (Data) throws -> Void) async throws {
        requests.append(text)
        if text == held { await withCheckedContinuation { waiting = $0 } }
        if failing.contains(text) { throw ChatError("Made-up failure. Made-up advice.") }
        if silent.contains(text) { throw URLError(.timedOut) }
        try receive(Data(text.utf8))
        if breaking.contains(text) { throw ChatError("Made-up break.") }
    }
}

@MainActor private final class TestAudioOutput: ReplyAudioOutput {
    var buffers: [Data] = []
    var completions: [@MainActor @Sendable () -> Void] = []
    var stopped = false
    var problem: (any Error)?
    var heard: [String] { buffers.map { String(decoding: $0, as: UTF8.self) } }
    func playAll() {
        let played = completions
        completions = []
        played.forEach { $0() }
    }
    func enqueue(_ data: Data, played: @escaping @MainActor @Sendable () -> Void) throws {
        if let problem { throw problem }
        buffers.append(data)
        completions.append(played)
    }
    func stop() { stopped = true }
}

@MainActor final class ReplySpeechTests: XCTestCase {
    private func until(_ what: String, line: UInt = #line, _ ready: () -> Bool) async throws {
        for _ in 0..<600 where !ready() { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertTrue(ready(), what, line: line)
    }

    /// Streams `parts` one by one, as a reply arrives, and completes the reply.
    private func stream(_ parts: [String], _ speech: ReplySpeech, _ source: TestSpeechSource) {
        var text = ""
        for (index, part) in parts.enumerated() {
            text += part + "\n"
            speech.progress("a", text: text, final: index == parts.count - 1) { try await source.speak($0, receive: $1) }
        }
    }

    func testAPartThatFailsLeavesTheRestOfTheReply() async throws {
        let cases: [(failing: Set<String>, breaking: Set<String>, heard: [String])] = [
            (["One."], [], ["Two.", "Three."]), (["Two."], [], ["One.", "Three."]), ([], ["One."], ["One.", "Two.", "Three."]),
            (["Three."], [], ["One.", "Two."])
        ]
        for (failing, breaking, heard) in cases {
            let output = TestAudioOutput(), source = TestSpeechSource(), speech = ReplySpeech { output }
            source.failing = failing
            source.breaking = breaking
            stream(["One.", "Two.", "Three."], speech, source)
            try await until("\(heard): the rest is spoken in order") { output.heard == heard && source.requests.count == 3 }
            try await until("\(heard): the message shows") { speech.error == UnspokenReply.part }
            XCTAssertEqual(speech.errorID, "a")
            XCTAssertEqual(speech.activeID, "a", "the last audio has not played")
            XCTAssertFalse(output.stopped, "queued audio is not cut")
            // The last answer may still be on its way, so play until the reply ends.
            try await until("\(heard): the reply ends") { output.playAll(); return speech.activeID == nil }
            XCTAssertEqual(source.requests, ["One.", "Two.", "Three."], "no second try")
            XCTAssertEqual(speech.error, UnspokenReply.part)
        }
    }

    /// A reply mostly comes complete, in one block, and `Speak reply` always has all of it.
    func testACompleteReplyIsCutIntoFewPartsAndAFailureCostsOnlyItsOwn() async throws {
        let long = "This one " + String(repeating: "goes on ", count: 90) + "and ends."
        let some = (1...30).map { "Sentence number \($0) has some more words." }
        let text = (some + [long] + some).joined(separator: " ")
        for button in [false, true] {
            func speak(failing: Set<String>) async throws -> (requests: [String], heard: [String], problem: String?) {
                let output = TestAudioOutput(), source = TestSpeechSource(), speech = ReplySpeech { output }
                source.failing = failing
                if button { speech.toggle("a", text: text) { try await source.speak($0, receive: $1) } }
                else { speech.progress("a", text: text, final: true) { try await source.speak($0, receive: $1) } }
                try await until("button \(button): the reply ends") { output.playAll(); return speech.activeID == nil }
                return (source.requests, output.heard, speech.error)
            }
            let whole = try await speak(failing: [])
            XCTAssertEqual(whole.requests.joined(separator: " "), text, "every word, in order")
            XCTAssertEqual(whole.heard, whole.requests)
            XCTAssertNil(whole.problem)
            XCTAssertEqual(whole.requests.filter { $0.count > 600 }, [long], "only one long sentence is larger")
            for (part, next) in zip(whole.requests, whole.requests.dropFirst()) {
                XCTAssertGreaterThanOrEqual(part.count + next.count + 1, 600,"two parts that fit into one are one request")
            }
            for lost in whole.requests {
                let rest = try await speak(failing: [lost])
                XCTAssertEqual(rest.requests, whole.requests)
                XCTAssertEqual(rest.heard, whole.requests.filter { $0 != lost })
                XCTAssertEqual(rest.problem, UnspokenReply.part)
            }
        }
    }

    /// #14631: the reply stays active until its very last audio has played.
    func testAReplyOfSeveralPartsPlaysAllOfThemBeforeItEnds() async throws {
        let sentences = (1...6).map { "Sentence \($0) says " + String(repeating: "some more ", count: 30) + "words." }
        let output = TestAudioOutput(), source = TestSpeechSource(), speech = ReplySpeech { output }
        speech.progress("a", text: sentences.joined(separator: " "), final: true) { try await source.speak($0, receive: $1) }
        try await until("every part is queued") { output.heard.joined(separator: " ") == sentences.joined(separator: " ") }
        XCTAssertGreaterThan(output.heard.count, 1)
        try await Task.sleep(for: .milliseconds(50))
        let played = output.completions
        XCTAssertEqual(played.count, output.heard.count)
        for done in played {
            XCTAssertEqual(speech.activeID, "a")
            XCTAssertFalse(output.stopped)
            done()
        }
        XCTAssertNil(speech.activeID)
        XCTAssertNil(speech.error)
    }

    func testAllSentencesThatAreCompleteGoTogether() async throws {
        let output = TestAudioOutput(), source = TestSpeechSource(), speech = ReplySpeech { output }
        speech.progress("a", text: "One. Two. Thr", final: false) { try await source.speak($0, receive: $1) }
        try await until("both are requested") { source.requests == ["One. Two."] }
        speech.progress("a", text: "One. Two. Three.", final: true) { try await source.speak($0, receive: $1) }
        try await until("the rest follows") { output.heard == ["One. Two.", "Three."] }
        speech.stop()
    }

    func testAServerThatIsAwayGetsThreeTries() async throws {
        let parts = ["One.", "Two.", "Three.", "Four.", "Five.", "Six."]
        for begun in [false, true] {
            let output = TestAudioOutput(), source = TestSpeechSource(), speech = ReplySpeech { output }
            source.failing = Set(begun ? Array(parts.dropFirst()) : parts)
            stream(parts, speech, source)
            let problem = (begun ? "The rest of this reply" : "This reply") + " was not spoken. Made-up failure."
            try await until("begun \(begun): it gives up with a message") { speech.error == problem }
            XCTAssertEqual(speech.activeID, begun ? "a" : nil, "queued audio plays to its end")
            output.playAll()
            XCTAssertNil(speech.activeID)
            XCTAssertEqual(source.requests, Array(parts.prefix(begun ? 4 : 3)))
        }
    }

    func testAServerThatDoesNotAnswerIsNotAskedAgain() async throws {
        let output = TestAudioOutput(), source = TestSpeechSource(), speech = ReplySpeech { output }
        source.silent = ["Two."]
        stream(["One.", "Two.", "Three."], speech, source)
        try await until("it gives up with a message") { speech.error == UnspokenReply.rest(begun: true, URLError(.timedOut)) }
        XCTAssertEqual(source.requests, ["One.", "Two."])
        XCTAssertEqual(speech.activeID, "a", "queued audio plays to its end")
        XCTAssertFalse(output.stopped)
        output.playAll()
        XCTAssertNil(speech.activeID)
    }

    func testStopInTheGapAfterAFailedPartEndsEverything() async throws {
        let output = TestAudioOutput(), source = TestSpeechSource(), speech = ReplySpeech { output }
        source.failing = ["Two."]
        source.held = "Three."
        stream(["One.", "Two.", "Three.", "Four."], speech, source)
        try await until("part 3 is requested") { source.requests.count == 3 }
        output.playAll() // Silence begins.
        XCTAssertEqual(speech.activeID, "a", "the microphone stays closed in the gap")
        speech.stop()
        XCTAssertNil(speech.activeID)
        source.release() // The answer arrives late.
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(output.heard, ["One."])
        XCTAssertEqual(source.requests.count, 3)
        XCTAssertNil(speech.activeID)
        XCTAssertEqual(speech.error, UnspokenReply.part, "no message about the stop")
    }

    func testABrokenPlayerEndsTheReplyAndUnusableAudioDoesNot() async throws {
        for (problem, requests) in [(URLError(.unknown) as any Error, 1), (ChatError("Received invalid voice audio."), 2)] {
            let output = TestAudioOutput(), source = TestSpeechSource(), speech = ReplySpeech { output }
            output.problem = problem
            stream(["One.", "Two."], speech, source)
            try await until("the reply ends with a message") { speech.activeID == nil && speech.error != nil }
            XCTAssertEqual(source.requests.count, requests)
        }
    }

    func testATitleStaysWithItsNameAndALineWithoutAWordIsNotRequested() async throws {
        let output = TestAudioOutput(), source = TestSpeechSource(), speech = ReplySpeech { output }
        speech.progress("a", text: "I saw Dr. Le", final: false) { try await source.speak($0, receive: $1) }
        XCTAssertNil(speech.activeID)
        stream(["I saw Dr. Lee.", "---", "Bye."], speech, source)
        try await until("both sentences are spoken") { output.heard == ["I saw Dr. Lee.", "Bye."] }
        XCTAssertEqual(source.requests, ["I saw Dr. Lee.", "Bye."])
        XCTAssertNil(speech.error)
        speech.stop()
    }

    func testAPassageTheServerLeavesOutIsShownAndTheRestIsSpoken() async throws {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [SkippedSpeechFixture.self]
        let session = NativeSession(port: 1, signer: .init(), challenge: "fixture", process: Process(),
                                    input: Pipe().fileHandleForWriting, configuration: config)
        defer { session.close() }
        let api = ChatAPI(session: session), output = TestAudioOutput()
        let speech = ReplySpeech { output }
        speech.toggle("one", text: "First, second. Third.") { try await api.speak($0, receive: $1) }
        try await until("the message shows") { speech.error == UnspokenReply.part }
        XCTAssertEqual(output.buffers, [Data([0, 0, 1, 0]), Data([1, 0, 0, 0])])
        XCTAssertFalse(output.stopped)
        try await until("it ends after its last audio") { output.playAll(); return speech.activeID == nil }
    }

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
