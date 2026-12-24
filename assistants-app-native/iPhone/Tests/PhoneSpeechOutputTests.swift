import CryptoKit
import XCTest
@testable import Trusty

/// Answers nothing; the speech source in these tests is made up.
private final class NoGateway: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() { client?.urlProtocol(self, didFailWithError: URLError(.notConnectedToInternet)) }
    override func stopLoading() {}
}

/// Keeps what it was asked to play. `playAll` stands for the time it takes to hear it.
@MainActor private final class MadeUpPlayer: PhoneSpeechPlayer {
    private(set) var heard: [Int16] = []
    private var waiting: [@MainActor @Sendable (ContinuousClock.Instant) -> Void] = []
    var broken = false
    var unplayed: Int { waiting.count }

    func schedule(_ data: Data, played: @escaping @MainActor @Sendable (ContinuousClock.Instant) -> Void) throws {
        if broken { throw PhonePlaybackError("The made-up player broke.") }
        heard.append(data.withUnsafeBytes { Int16(littleEndian: $0.loadUnaligned(as: Int16.self)) })
        waiting.append(played)
    }
    func setPaused(_ paused: Bool, apply: Bool) {}
    func stop() { waiting = [] }

    func playAll() {
        let done = waiting
        waiting = []
        for played in done { played(.now) }
    }
    /// The sentences heard, in order, each named once.
    var order: [Int16] { heard.reduce(into: []) { if $0.last != $1 { $0.append($1) } } }
}

/// A speech source under the test's control. Each sentence's audio carries its own sample value.
@MainActor private final class MadeUpSource {
    enum Answer { case audio(frames: Int), held(frames: Int), fails, breaksOff }
    private let answers: [String: [Answer]]
    private(set) var requests: [String] = []
    private var held: CheckedContinuation<Void, Never>?
    var isHolding: Bool { held != nil }

    init(_ answers: [String: [Answer]]) { self.answers = answers }

    /// Ends the made-up wait. The source ignores cancellation, as a late network answer can.
    func release() {
        held?.resume()
        held = nil
    }

    func speak(_ text: String, receive: @MainActor @Sendable (Data) async throws -> Void) async throws {
        let script = answers[text] ?? [.audio(frames: 100)]
        let attempt = requests.filter { $0 == text }.count
        requests.append(text)
        let value = Int16(text.first?.wholeNumberValue ?? 0) * 1000
        switch script[min(attempt, script.count - 1)] {
        case .audio(let frames): try await send(value, frames, receive)
        case .held(let frames):
            await withCheckedContinuation { held = $0 }
            try await send(value, frames, receive)
        case .fails: throw ChatError("Made-up failure.")
        case .breaksOff:
            try await send(value, 100, receive)
            throw ChatError("Made-up break.")
        }
    }

    private func send(_ value: Int16, _ frames: Int, _ receive: @MainActor @Sendable (Data) async throws -> Void) async throws {
        var left = frames
        while left > 0 {
            let count = min(left, 4096)
            try await receive([Int16](repeating: value.littleEndian, count: count).withUnsafeBytes { Data($0) })
            left -= count
        }
    }
}

/// Why: #14217: a spoken reply stopped after its first sentence.
/// What: drives `PhoneSpeechOutput`, and `PhoneVoiceChat` on top of it, with a made-up source and player.
/// No test waits for real time: the slow answer is held until the test releases it.
/// Test: the methods below.
@MainActor final class PhoneSpeechOutputTests: XCTestCase {
    private static let text = "1 is first. 2 is second. 3 is third."
    private static let sentences = ["1 is first.", "2 is second.", "3 is third."]
    private let key = ThreadKey(assistant: "sample", thread: "thread")

    private func until(_ what: String, line: UInt = #line, _ condition: () -> Bool) async {
        for _ in 0..<20_000 where !condition() { await Task.yield() }
        let met = condition()
        XCTAssertTrue(met, what, line: line)
    }

    private func settle() async { for _ in 0..<200 { await Task.yield() } }

    private func makeAPI() -> ChatAPI {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [NoGateway.self]
        #if targetEnvironment(simulator)
        let signer = PhoneSigningKey.simulator(P256.Signing.PrivateKey())
        #else
        let signer = PhoneSigningKey.enclave(try! SecureEnclave.P256.Signing.PrivateKey())
        #endif
        return ChatAPI(session: NativeSession(key: signer, base: URL(string: "https://offline.invalid/api")!,
                                              challenge: "made-up", configuration: config))
    }

    private func makeOutput(_ source: MadeUpSource, _ player: MadeUpPlayer) -> PhoneSpeechOutput {
        PhoneSpeechOutput(player: player, source: { try await source.speak($0, receive: $1) }, retryPause: {})
    }

    private func makeChat(_ source: MadeUpSource, _ player: MadeUpPlayer) -> (PhoneVoiceChat, ChatStore) {
        let store = ChatStore(api: makeAPI())
        store.selection = key
        store.messages[key] = [Message(id: "t1", fromUser: false, text: Self.text, replyTurnID: "t1")]
        let chat = PhoneVoiceChat(output: makeOutput(source, player))
        chat.attach(store: store, key: key)
        chat.voice.simulateRecognition([], mode: .awake)
        return (chat, store)
    }

    /// Speaks `passages`; `failed` runs for each sentence reported as failed.
    private func speak(_ passages: [String], _ output: PhoneSpeechOutput,
                       prepare: @escaping @MainActor () -> Void = {},
                       failed: @escaping @MainActor () -> Void = {}) -> Task<Void, Error> {
        let api = makeAPI()
        return Task {
            var left = passages
            try await output.speak(next: { left.isEmpty ? nil : left.removeFirst() }, api: api,
                                   prepareNext: prepare, onSentenceFailed: { _ in failed() }, beforePlay: {}, onSpeechPlayed: { _ in })
        }
    }

    func testTheNextSentenceIsRequestedWhileEarlierAudioStillPlays() async throws {
        // Ten seconds of audio for sentence 1. Longest silence allowed here: none.
        let source = MadeUpSource([Self.sentences[0]: [.audio(frames: 240_000)]]), player = MadeUpPlayer()
        var prepares = 0
        let run = speak(Self.sentences, makeOutput(source, player), prepare: { prepares += 1 })
        await until("all sentences are ready before the first one ends") { player.order == [1000, 2000, 3000] }
        XCTAssertGreaterThan(player.unplayed, 0, "nothing has finished playing yet")
        XCTAssertEqual(prepares, 6, "a warm worker is asked for at each request and at each first audio")
        await settle()
        player.playAll()
        try await run.value
    }

    func testReadAheadIsBounded() async throws {
        let source = MadeUpSource([Self.sentences[0]: [.audio(frames: 3 * PhoneSpeechOutput.readAheadFrames)]])
        let player = MadeUpPlayer()
        let run = speak(Self.sentences, makeOutput(source, player))
        await until("audio arrives") { player.unplayed * 4096 >= PhoneSpeechOutput.readAheadFrames }
        await settle()
        XCTAssertLessThanOrEqual(player.unplayed * 4096, PhoneSpeechOutput.readAheadFrames + 2 * 4096)
        run.cancel()
        _ = await run.result
    }

    func testASlowSentenceIsAGapAndNotTheEnd() async {
        let source = MadeUpSource([Self.sentences[1]: [.held(frames: 100)]]), player = MadeUpPlayer()
        let (chat, store) = makeChat(source, player)
        chat.read("t1", store: store, key: key)
        XCTAssertTrue(chat.speaking, "preparing counts as speaking")
        await until("sentence 2 is requested") { source.isHolding }
        player.playAll() // Sentence 1 ends; silence begins.
        await settle()
        XCTAssertTrue(chat.speaking)
        XCTAssertTrue(chat.playbackLive, "the microphone stays closed in the gap")
        XCTAssertEqual(player.order, [1000])
        source.release()
        await until("the rest is spoken in order") { player.order == [1000, 2000, 3000] }
        await settle()
        player.playAll()
        await until("the reply ends after its last word") { !chat.speaking }
        XCTAssertFalse(chat.playbackLive)
        XCTAssertNil(store.errors[key])
        XCTAssertEqual(source.requests, Self.sentences)
        chat.disconnect()
    }

    func testAFailedSentenceIsShownAndTheRestIsSpoken() async {
        let source = MadeUpSource([Self.sentences[1]: [.fails]]), player = MadeUpPlayer()
        let (chat, store) = makeChat(source, player)
        chat.read("t1", store: store, key: key)
        await until("sentence 3 is spoken") { player.order == [1000, 3000] }
        XCTAssertTrue(chat.speaking)
        XCTAssertEqual(store.errors[key]?.contains("was not spoken"), true, "shown at once, before the reply ends")
        XCTAssertEqual(source.requests.filter { $0 == Self.sentences[1] }.count, 2, "one retry")
        await settle()
        player.playAll()
        await until("the reply ends") { !chat.speaking }
        XCTAssertEqual(store.errors[key]?.contains("was not spoken"), true)
        chat.disconnect()
    }

    func testARetryThatWorksIsNotAFailure() async throws {
        let source = MadeUpSource([Self.sentences[1]: [.fails, .audio(frames: 100)]]), player = MadeUpPlayer()
        var failures = 0
        let run = speak(Self.sentences, makeOutput(source, player), failed: { failures += 1 })
        await until("every sentence is spoken") { player.order == [1000, 2000, 3000] }
        await settle()
        player.playAll()
        try await run.value
        XCTAssertEqual(failures, 0)
    }

    func testASentenceThatBreaksOffIsNotSpokenTwice() async {
        let source = MadeUpSource([Self.sentences[1]: [.breaksOff]]), player = MadeUpPlayer()
        var failures = 0
        let run = speak(Self.sentences, makeOutput(source, player), failed: { failures += 1 })
        await until("sentence 3 is spoken") { player.order == [1000, 2000, 3000] }
        await settle()
        player.playAll()
        if case .success = await run.result { XCTFail("the broken sentence must be reported") }
        XCTAssertEqual(source.requests, Self.sentences)
        XCTAssertEqual(failures, 1)
    }

    func testALostConnectionEndsTheReplyWithAnError() async {
        let passages = (1...6).map { "\($0) is here." }
        let source = MadeUpSource(Dictionary(uniqueKeysWithValues: passages.map { ($0, [.fails]) }))
        let run = speak(passages, makeOutput(source, MadeUpPlayer()))
        if case .success = await run.result { XCTFail("the user must see that speech failed") }
        XCTAssertEqual(Set(source.requests).count, PhoneSpeechOutput.failedSentenceLimit)
    }

    func testABrokenPlayerEndsTheReplyAtOnce() async {
        let source = MadeUpSource([:]), player = MadeUpPlayer()
        player.broken = true
        let run = speak(Self.sentences, makeOutput(source, player))
        if case .success = await run.result { XCTFail("the user must see that speech failed") }
        XCTAssertEqual(source.requests, [Self.sentences[0]])
    }

    func testTextWithoutAWordIsNotRequested() async throws {
        let source = MadeUpSource([:]), player = MadeUpPlayer()
        let run = speak([Self.sentences[0], "---", Self.sentences[2]], makeOutput(source, player))
        await until("both sentences are spoken") { player.order == [1000, 3000] }
        await settle()
        player.playAll()
        try await run.value
        XCTAssertEqual(source.requests, [Self.sentences[0], Self.sentences[2]])
    }

    func testStopQuestionAndDisconnectEndSpeechWithoutLateAudio() async {
        // A lock and a thread change both call `disconnect` (TrustyPhone.swift).
        let ends: [(String, @MainActor (PhoneVoiceChat) -> Void)] = [
            ("stop", { $0.stopReading() }),
            ("question", { $0.voice.onUtterance?("A new question") }),
            ("disconnect", { $0.disconnect() }),
        ]
        for (name, end) in ends {
            let source = MadeUpSource([Self.sentences[1]: [.held(frames: 100)]]), player = MadeUpPlayer()
            let (chat, store) = makeChat(source, player)
            chat.read("t1", store: store, key: key)
            await until("\(name): sentence 2 is requested") { source.isHolding }
            end(chat)
            XCTAssertFalse(chat.speaking, name)
            XCTAssertFalse(chat.playbackLive, name)
            XCTAssertEqual(player.unplayed, 0, "\(name): queued audio is dropped")
            source.release() // The answer arrives late.
            await settle()
            XCTAssertEqual(player.order, [1000], "\(name): no late audio")
            XCTAssertEqual(source.requests, Array(Self.sentences.prefix(2)), "\(name): no further request")
            chat.disconnect()
        }
    }
}
