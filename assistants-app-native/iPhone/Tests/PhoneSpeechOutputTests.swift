import CryptoKit
import os
import XCTest
@testable import Trusty

@MainActor private final class Flag { var isSet = false }

/// Keeps what it was asked to play. `playAll` stands for the time it takes to hear it.
@MainActor private final class MadeUpPlayer: PhoneSpeechPlayer {
    private(set) var heard: [Int16] = []
    private var waiting: [(frames: Int, played: @MainActor @Sendable (ContinuousClock.Instant) -> Void)] = []
    private(set) var playedFrames = 0
    var broken = false
    var unplayed: Int { waiting.count }

    func schedule(_ data: Data, played: @escaping @MainActor @Sendable (ContinuousClock.Instant) -> Void) throws {
        if broken { throw PhonePlaybackError("The made-up player broke.") }
        heard.append(data.withUnsafeBytes { Int16(littleEndian: $0.loadUnaligned(as: Int16.self)) })
        waiting.append((data.count / 2, played))
    }
    func setPaused(_ paused: Bool, apply: Bool) {}
    func stop() { waiting = [] }

    func playNext() {
        guard !waiting.isEmpty else { return }
        let buffer = waiting.removeFirst()
        playedFrames += buffer.frames
        buffer.played(.now)
    }
    func playAll() { for _ in 0..<waiting.count { playNext() } }
    /// The sentences heard, in order, each named once.
    var order: [Int16] { heard.reduce(into: []) { if $0.last != $1 { $0.append($1) } } }
}

/// A speech source under the test's control. Each sentence's audio carries its own sample value.
@MainActor private final class MadeUpSource {
    enum Answer { case audio(frames: Int), held(frames: Int), fails, lost(URLError.Code), breaksOff }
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
        case .lost(let code): throw URLError(code)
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
/// The slow answer is held until the test releases it, so a passing test waits for no real time.
/// A condition that is never met fails after five seconds; no test waits without end.
/// Test: the methods below.
@MainActor final class PhoneSpeechOutputTests: XCTestCase {
    private static let text = "1 is first. 2 is second. 3 is third."
    private static let sentences = ["1 is first.", "2 is second.", "3 is third."]
    private let key = ThreadKey(assistant: "sample", thread: "thread")

    private func until(_ what: String, line: UInt = #line, _ condition: () -> Bool) async {
        let deadline = ContinuousClock.now + .seconds(5)
        while !condition(), ContinuousClock.now < deadline { await Task.yield() }
        let met = condition()
        XCTAssertTrue(met, what, line: line)
    }

    private func settle() async { for _ in 0..<200 { await Task.yield() } }

    /// The run's outcome. A run that does not end by itself fails the test and is cancelled.
    private func outcome(_ run: Task<Void, Error>, _ source: MadeUpSource, line: UInt = #line) async -> Result<Void, Error> {
        let ended = Flag()
        Task { _ = await run.result; ended.isSet = true }
        await until("the reply ends by itself", line: line) { ended.isSet }
        if !ended.isSet {
            run.cancel()
            source.release()
        }
        return await run.result
    }

    private func makeAPI(_ gateway: URLProtocol.Type = NoGateway.self) -> ChatAPI {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [gateway]
        #if targetEnvironment(simulator)
        let signer = PhoneSigningKey.simulator(P256.Signing.PrivateKey())
        #else
        let signer = PhoneSigningKey.enclave(try! SecureEnclave.P256.Signing.PrivateKey())
        #endif
        return ChatAPI(session: NativeSession(key: signer, base: URL(string: "https://offline.invalid/api")!,
                                              challenge: "made-up", configuration: config))
    }

    private func makeOutput(_ source: MadeUpSource, _ player: MadeUpPlayer,
                            pause: @escaping @MainActor () async throws -> Void = {}) -> PhoneSpeechOutput {
        PhoneSpeechOutput(player: player, source: { try await source.speak($0, receive: $1) }, retryPause: pause)
    }

    private func makeChat(_ source: MadeUpSource, _ player: MadeUpPlayer,
                          gateway: URLProtocol.Type = NoGateway.self,
                          pause: @escaping @MainActor () async throws -> Void = {}) -> (PhoneVoiceChat, ChatStore) {
        let store = ChatStore(api: makeAPI(gateway))
        store.selection = key
        store.messages[key] = [Message(id: "t1", fromUser: false, text: Self.text, replyTurnID: "t1")]
        let chat = PhoneVoiceChat(output: makeOutput(source, player, pause: pause))
        chat.attach(store: store, key: key)
        chat.voice.simulateRecognition([], mode: .awake)
        return (chat, store)
    }

    /// Speaks `passages`; `failed` runs for each message about a failed sentence.
    private func speak(_ passages: [String], _ output: PhoneSpeechOutput,
                       prepare: @escaping @MainActor () -> Void = {},
                       failed: @escaping @MainActor () -> Void = {}) -> Task<Void, Error> {
        let api = makeAPI()
        return Task {
            var left = passages
            try await output.speak(next: { left.isEmpty ? nil : left.removeFirst() }, api: api,
                                   prepareNext: prepare, onPartUnspoken: failed, beforePlay: {}, onSpeechPlayed: { _ in })
        }
    }

    func testADelayedSecondSentenceLeavesNoSilence() async {
        // Issue criterion 1: ten seconds of audio, then an answer that takes five. Silence allowed: 0 s.
        let source = MadeUpSource([Self.sentences[0]: [.audio(frames: 240_000)], Self.sentences[1]: [.held(frames: 100)]])
        let player = MadeUpPlayer()
        let (chat, store) = makeChat(source, player)
        chat.read("t1", store: store, key: key)
        await until("sentence 2 is requested before any audio has played") { source.isHolding }
        XCTAssertEqual(player.playedFrames, 0)
        while player.playedFrames < 120_000, player.unplayed > 0 { // Five seconds are heard.
            player.playNext()
            for _ in 0..<5 { await Task.yield() }
        }
        XCTAssertGreaterThanOrEqual(player.playedFrames, 120_000)
        XCTAssertGreaterThan(player.unplayed, 0, "sentence 1 still plays when the answer arrives")
        XCTAssertEqual(player.order, [1000])
        source.release()
        await until("the rest is spoken in order") { player.order == [1000, 2000, 3000] }
        XCTAssertGreaterThan(player.unplayed, 0, "no silence before the last sentence")
        XCTAssertTrue(chat.speaking)
        await settle()
        player.playAll()
        await until("the reply ends after its last word") { !chat.speaking }
        XCTAssertNil(store.errors[key])
        XCTAssertEqual(source.requests, Self.sentences)
        chat.disconnect()
        source.release()
    }

    func testAReplyThatBreaksOffEndsSpeechAfterTheTextReceived() async {
        let ends: [(String, @MainActor (ChatStore, Task<Void, Never>) async -> Void)] = [
            ("failed", { _, _ in BrokenReplyGateway.breakOff() }),
            ("cancelled", { _, sending in sending.cancel() }),
            ("stopped", { [key] store, _ in await store.stop(key); BrokenReplyGateway.breakOff() }),
        ]
        for (name, end) in ends {
            let source = MadeUpSource([:]), player = MadeUpPlayer()
            let (chat, store) = makeChat(source, player, gateway: BrokenReplyGateway.self)
            store.messages[key] = []
            store.drafts[key] = "A question"
            let sending = Task { await chat.send(store: store, key: key) }
            await until("\(name): the first text arrives") { store.messages[key]?.last?.text == "1 is first. 2 is sec" }
            chat.progress(store: store, key: key) // PhoneChat calls this on each text change.
            await until("\(name): sentence 1 is spoken") { player.order == [1000] }
            await end(store, sending)
            await until("\(name): the turn ends") { !store.busy.contains(key) }
            await until("\(name): the rest of the received text is spoken") { player.order == [1000, 2000] }
            await settle()
            player.playAll()
            await until("\(name): speech ends, so the microphone is live again") { !chat.speaking }
            XCTAssertFalse(chat.playbackLive, name)
            XCTAssertNotNil(store.errors[key], "\(name): the error stays visible")
            sending.cancel()
            chat.disconnect()
        }
    }

    /// `PhoneVoice` keeps this private; true means that it does not listen.
    private func isWaiting(_ chat: PhoneVoiceChat) -> Bool? {
        Mirror(reflecting: chat.voice).descendant("waiting") as? Bool
    }

    /// A spoken question whose reply has streamed no full sentence yet.
    private func makeChatWithAFragment(_ source: MadeUpSource, _ player: MadeUpPlayer) async -> (PhoneVoiceChat, ChatStore) {
        let (chat, store) = makeChat(source, player, gateway: BrokenReplyGateway.self)
        store.messages[key] = []
        BrokenReplyGateway.text.withLock { $0 = "1 is fir" }
        defer { BrokenReplyGateway.text.withLock { $0 = BrokenReplyGateway.firstText } }
        chat.voice.onUtterance?("A question")
        await until("the first text arrives") { store.messages[key]?.last?.text == "1 is fir" }
        chat.progress(store: store, key: key) // The view calls this on each text change.
        XCTAssertEqual(chat.reply.turn, "t1")
        XCTAssertFalse(chat.speaking)
        XCTAssertEqual(isWaiting(chat), true)
        return (chat, store)
    }

    func testStopBeforeTheFirstSentenceSpeaksNothing() async {
        let source = MadeUpSource([:]), player = MadeUpPlayer()
        let (chat, store) = await makeChatWithAFragment(source, player)
        await store.stop(key)
        XCTAssertTrue(store.stopping.contains(key))
        BrokenReplyGateway.breakOff()
        await until("the turn ends") { !store.busy.contains(key) }
        await settle()
        XCTAssertFalse(chat.speaking)
        XCTAssertEqual(source.requests, [])
        await until("the microphone is live again") { isWaiting(chat) == false && !chat.speaking }
        XCTAssertNil(chat.heldTurn)

        store.messages[key] = [Message(id: "t2", fromUser: false, text: Self.text, replyTurnID: "t2")]
        chat.read("t2", store: store, key: key)
        await until("a later turn is spoken") { player.order == [1000, 2000, 3000] }
        XCTAssertEqual(source.requests, Self.sentences)
        await settle()
        player.playAll()
        await until("the later turn ends") { !chat.speaking }
        chat.disconnect()
    }

    func testStopWhileTheFirstSentenceIsPreparedSpeaksNothing() async {
        let source = MadeUpSource([Self.sentences[0]: [.held(frames: 100)]]), player = MadeUpPlayer()
        let (chat, store) = makeChat(source, player, gateway: BrokenReplyGateway.self)
        store.messages[key] = []
        chat.voice.onUtterance?("A question")
        await until("the first text arrives") { store.messages[key]?.last?.text == BrokenReplyGateway.firstText }
        chat.progress(store: store, key: key) // The view calls this on each text change.
        await until("sentence 1 is requested") { source.isHolding }
        XCTAssertTrue(chat.speaking)
        XCTAssertFalse(chat.playbackLive)
        await store.stop(key)
        source.release() // The audio arrives while the server still ends the turn.
        await settle()
        XCTAssertTrue(store.busy.contains(key), "the reply has not ended yet")
        XCTAssertEqual(player.order, [])
        BrokenReplyGateway.breakOff()
        await until("the turn ends") { !store.busy.contains(key) }
        await settle()
        XCTAssertEqual(player.order, [], "neither the queued sentence nor the rest is spoken")
        XCTAssertEqual(source.requests, [Self.sentences[0]])
        await until("the microphone is live again") { isWaiting(chat) == false && !chat.speaking }

        store.messages[key] = [Message(id: "t2", fromUser: false, text: "2 is second.", replyTurnID: "t2")]
        chat.read("t2", store: store, key: key)
        await until("a later turn is spoken") { player.order == [2000] }
        await settle()
        player.playAll()
        await until("the later turn ends") { !chat.speaking }
        chat.disconnect()
    }

    func testAFailedStopBeforeTheFirstAudioSilencesTheTurn() async {
        BrokenReplyGateway.stopFails.withLock { $0 = true }
        defer {
            BrokenReplyGateway.stopFails.withLock { $0 = false }
            BrokenReplyGateway.text.withLock { $0 = BrokenReplyGateway.firstText }
        }
        // Stop after a fragment reached the voice queue, and Stop before any text did.
        let cases = [("1 is fir", "st. 2 is sec", true), ("1 is first. 2 is sec", "ond. 3 is th", false)]
        for (text, rest, queued) in cases {
            BrokenReplyGateway.text.withLock { $0 = text }
            let source = MadeUpSource([:]), player = MadeUpPlayer()
            let (chat, store) = makeChat(source, player, gateway: BrokenReplyGateway.self)
            store.messages[key] = []
            chat.voice.onUtterance?("A question")
            await until("\(text): the first text arrives") { store.messages[key]?.last?.text == text }
            if queued { chat.progress(store: store, key: key) } // The view calls this on each text change.
            await store.stop(key)
            XCTAssertFalse(store.stopping.contains(key), "\(text): the Stop request failed")
            XCTAssertNil(chat.heldTurn, "\(text): the reply text shows")
            BrokenReplyGateway.more(rest)
            await until("\(text): the reply goes on") { store.messages[key]?.last?.text == text + rest }
            chat.progress(store: store, key: key)
            await settle()
            XCTAssertEqual(source.requests, [], text)
            BrokenReplyGateway.breakOff()
            await until("\(text): the turn ends") { !store.busy.contains(key) }
            await settle()
            XCTAssertEqual(source.requests, [], text)
            XCTAssertEqual(store.messages[key]?.last?.text, text + rest)
            await until("\(text): the microphone is live again") { isWaiting(chat) == false && !chat.speaking }

            store.messages[key] = [Message(id: "t2", fromUser: false, text: "2 is second.", replyTurnID: "t2")]
            chat.read("t2", store: store, key: key)
            await until("\(text): the next turn is spoken") { player.order == [2000] }
            await settle()
            player.playAll()
            await until("\(text): the next turn ends") { !chat.speaking }
            chat.disconnect()
        }
    }

    func testAReplyThatBreaksOffWithVoiceModeOffSpeaksNothing() async {
        let source = MadeUpSource([:]), player = MadeUpPlayer()
        let (chat, store) = await makeChatWithAFragment(source, player)
        chat.voice.stop() // An audio interruption ends in this call.
        BrokenReplyGateway.breakOff()
        await until("the turn ends") { !store.busy.contains(key) }
        await settle()
        XCTAssertFalse(chat.speaking)
        XCTAssertEqual(source.requests, [])
        XCTAssertEqual(player.order, [])
        chat.disconnect()
    }

    func testSendDuringDictationWaitsForTheLastWords() async {
        // It is here for the gateway, which accepts a turn. The last result arrives late, or never.
        for (last, sent) in [("a table for two", "Book a table for two"), (nil, "Book a table")] as [(String?, String)] {
            let (chat, store) = makeChat(MadeUpSource([:]), MadeUpPlayer(), gateway: BrokenReplyGateway.self)
            store.messages[key] = []
            store.drafts[key] = "Book"
            chat.voice.simulateRecognition(["a table"], mode: .dictation)
            let sending = Task { await chat.send(store: store, key: key) }
            await until("Send ends the dictation") { chat.voice.awaitsLastResult }
            XCTAssertFalse(store.busy.contains(key), "nothing is sent before the last words")
            if let last { chat.voice.simulateLastResult(last) }
            await until("the reply streams") { store.messages[key]?.last?.text == BrokenReplyGateway.firstText }
            XCTAssertEqual(store.messages[key]?.first?.text, sent)
            XCTAssertEqual(store.drafts[key], "")
            XCTAssertEqual(chat.voice.mode, .off)
            BrokenReplyGateway.breakOff()
            await until("the turn ends") { !store.busy.contains(key) }
            sending.cancel()
            chat.disconnect()
        }
    }

    func testADoubleTapOrAThreadChangeDuringTheSendWaitSendsOneMessageToItsOwnThread() async {
        let other = ThreadKey(assistant: "sample", thread: "other")
        for changesThread in [false, true] {
            let name = changesThread ? "thread change" : "double tap"
            let (chat, store) = makeChat(MadeUpSource([:]), MadeUpPlayer(), gateway: BrokenReplyGateway.self)
            store.messages = [key: [], other: []]
            store.drafts[key] = "Book"
            chat.voice.simulateRecognition(["a table"], mode: .dictation)
            var sending = [Task { await chat.send(store: store, key: key) }]
            await until("\(name): Send ends the dictation") { chat.voice.awaitsLastResult }
            if changesThread {
                store.selection = other
                chat.disconnect() // The view calls this on a thread change.
            } else {
                sending.append(Task { await chat.send(store: store, key: key) })
                await settle()
                chat.voice.simulateLastResult("a table")
            }
            await until("\(name): the reply streams") { store.messages[key]?.last?.text == BrokenReplyGateway.firstText }
            BrokenReplyGateway.breakOff()
            await until("\(name): the turn ends") { !store.busy.contains(key) }
            sending.forEach { $0.cancel() }
            for task in sending { await task.value }
            XCTAssertEqual(store.messages[key]?.filter(\.fromUser).map(\.text), ["Book a table"], name)
            XCTAssertEqual(store.messages[other]?.count, 0, name)
            XCTAssertEqual(store.drafts.filter { !$0.value.isEmpty }, [:], name)
            chat.disconnect()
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
        try await outcome(run, source).get()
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
        source.release()
    }

    func testAFailedSentenceIsShownAndTheRestIsSpoken() async {
        let source = MadeUpSource([Self.sentences[1]: [.fails]]), player = MadeUpPlayer()
        let (chat, store) = makeChat(source, player)
        chat.read("t1", store: store, key: key)
        await until("sentence 3 is spoken") { player.order == [1000, 3000] }
        XCTAssertTrue(chat.speaking)
        XCTAssertEqual(store.errors[key]?.contains("was not spoken"), true, "shown at once, before the reply ends")
        XCTAssertEqual(source.requests.filter { $0 == Self.sentences[1] }.count, 1, "no second try")
        await settle()
        player.playAll()
        await until("the reply ends") { !chat.speaking }
        XCTAssertEqual(store.errors[key]?.contains("was not spoken"), true)
        chat.disconnect()
    }

    func testAShortDropDoesNotEndTheReply() async throws {
        let passages = (1...5).map { "\($0) is here." }
        let source = MadeUpSource(Dictionary(uniqueKeysWithValues: passages.map {
            ($0, [.lost(.networkConnectionLost), .audio(frames: 100)])
        })), player = MadeUpPlayer()
        var pauses = 0, messages = 0
        let run = speak(passages, makeOutput(source, player, pause: { pauses += 1 }), failed: { messages += 1 })
        await until("every sentence is spoken") { player.order == [1000, 2000, 3000, 4000, 5000] }
        await settle()
        player.playAll()
        try await outcome(run, source).get()
        XCTAssertEqual(pauses, 5, "one wait before each second try")
        XCTAssertEqual(messages, 0)
    }

    func testARefusalOrASignOutIsNotTriedAgain() async {
        for answer in [MadeUpSource.Answer.fails, .lost(.cancelled), .lost(.userAuthenticationRequired)] {
            let source = MadeUpSource([Self.sentences[1]: [answer, .audio(frames: 100)]]), player = MadeUpPlayer()
            var pauses = 0
            let run = speak(Self.sentences, makeOutput(source, player, pause: { pauses += 1 }))
            await until("\(answer): sentence 3 is spoken") { player.order.last == 3000 }
            await settle()
            player.playAll()
            if case .success = await outcome(run, source) { XCTFail("\(answer): the user must see it") }
            XCTAssertEqual(source.requests, Self.sentences, "\(answer)")
            XCTAssertEqual(pauses, 0, "\(answer)")
        }
    }

    func testAServerThatDoesNotAnswerIsAskedTwice() async {
        let passages = (1...6).map { "\($0) is here." }
        let away = MadeUpSource(Dictionary(uniqueKeysWithValues: passages.map { ($0, [.lost(.timedOut)]) }))
        if case .failure(let error) = await outcome(speak(passages, makeOutput(away, MadeUpPlayer())), away) {
            XCTAssertEqual(error.localizedDescription, UnspokenReply.rest(begun: false, URLError(.timedOut)))
        } else { XCTFail("the user must see it") }
        XCTAssertEqual(away.requests, [passages[0], passages[0]])

        // One time-out alone does not end the reply. Three lost sentences do, each after its second try.
        let source = MadeUpSource(Dictionary(uniqueKeysWithValues: passages.map { ($0, [.lost(.timedOut), .lost(.networkConnectionLost)]) }))
        if case .success = await outcome(speak(passages, makeOutput(source, MadeUpPlayer())), source) { XCTFail("the user must see it") }
        XCTAssertEqual(source.requests, passages.prefix(3).flatMap { [$0, $0] })
    }

    func testStopDuringTheWaitBeforeTheSecondTryEndsEverything() async {
        let ends: [(String, @MainActor (PhoneVoiceChat) -> Void)] = [
            ("stop", { $0.stopReading() }),
            ("question", { $0.voice.onUtterance?("A new question") }),
            ("disconnect", { $0.disconnect() }) // A lock and a thread change.
        ]
        for (name, end) in ends {
            let source = MadeUpSource([Self.sentences[1]: [.lost(.networkConnectionLost), .audio(frames: 100)]]), player = MadeUpPlayer()
            var wait: CheckedContinuation<Void, Never>?
            // This wait ignores cancellation, so the check after it is tested too.
            let (chat, store) = makeChat(source, player, pause: { await withCheckedContinuation { wait = $0 } })
            chat.read("t1", store: store, key: key)
            await until("\(name): the wait begins") { wait != nil }
            XCTAssertTrue(chat.speaking, name)
            end(chat)
            XCTAssertFalse(chat.speaking, name)
            XCTAssertFalse(chat.playbackLive, name)
            XCTAssertEqual(player.unplayed, 0, name)
            wait?.resume()
            await settle()
            XCTAssertEqual(source.requests, Array(Self.sentences.prefix(2)), "\(name): no second try")
            XCTAssertEqual(player.order, [1000], name)
            chat.disconnect()
        }
    }

    func testTheMessageComesOnceAndThreeFailuresMustBeInARow() async {
        let passages = (1...7).map { "\($0) is here." }
        let source = MadeUpSource(Dictionary(uniqueKeysWithValues: [1, 2, 4, 5, 7].map { (passages[$0 - 1], [.fails]) }))
        let player = MadeUpPlayer()
        var messages = 0
        let run = speak(passages, makeOutput(source, player), failed: { messages += 1 })
        await until("every sentence is requested once") { source.requests == passages }
        await settle()
        player.playAll()
        if case .failure(let error) = await outcome(run, source) {
            XCTAssertEqual(error.localizedDescription, UnspokenReply.part)
        } else { XCTFail("the user must see it") }
        XCTAssertEqual(player.order, [3000, 6000])
        XCTAssertEqual(messages, 1)
    }

    func testAPartTheServerLeavesOutDoesNotEndTheReply() async {
        typealias Gateway = SpeechStreamGateway
        let end = #"{"done":true}"#, skipped = #"{"skipped":1}"#, refused = #"{"error":"Marin left out part of this reply."}"#
        let one = Gateway.audio(1000), two = Gateway.audio(2000), three = Gateway.audio(3000), four = Gateway.audio(4000)
        let cases: [(name: String, answers: [[String]], heard: [Int16], problem: String?)] = [
            ("nothing left out", [[one, end], [two, end], [three, end]], [1000, 2000, 3000], nil),
            ("in the middle of a sentence", [[one, end], [two, skipped, four, end], [three, end]], [1000, 2000, 4000, 3000], UnspokenReply.part),
            ("the start of a sentence", [[one, end], [skipped, two, end], [three, end]], [1000, 2000, 3000], UnspokenReply.part),
            ("the last passage of the first sentence", [[one, refused], [two, end], [three, end]], [1000, 2000, 3000], UnspokenReply.part),
            ("a whole sentence", [[one, end], [refused], [three, end]], [1000, 3000], UnspokenReply.part)
        ]
        for (name, answers, heard, problem) in cases {
            Gateway.answers.withLock { $0 = answers }
            let player = MadeUpPlayer(), store = ChatStore(api: makeAPI(Gateway.self))
            store.selection = key
            store.messages[key] = [Message(id: "t1", fromUser: false, text: Self.text, replyTurnID: "t1")]
            let chat = PhoneVoiceChat(output: PhoneSpeechOutput(player: player))
            chat.attach(store: store, key: key)
            chat.voice.simulateRecognition([], mode: .awake)
            chat.read("t1", store: store, key: key)
            await until("\(name): all that has audio is queued in order") { player.order == heard }
            XCTAssertTrue(Gateway.answers.withLock { $0.isEmpty }, "\(name): one request per sentence")
            XCTAssertTrue(chat.speaking, "\(name): the microphone waits for the last audio")
            await until("\(name): the stream is read to its end") { store.errors[key] == problem }
            XCTAssertNil(chat.heldTurn, "\(name): the text shows")
            // The end of the last stream may still be on its way, so play until the reply ends.
            await until("\(name): the reply ends") { player.playAll(); return !chat.speaking }
            XCTAssertEqual(store.errors[key], problem, name)
            chat.disconnect()
        }
    }

    func testAServerThatGoesAwayEndsTheReplyAfterTheQueuedAudio() async {
        let passages = (1...9).map { "\($0) is here." }
        let source = MadeUpSource(Dictionary(uniqueKeysWithValues: passages.dropFirst().map { ($0, [.fails]) })), player = MadeUpPlayer()
        let (chat, store) = makeChat(source, player)
        store.messages[key] = [Message(id: "t1", fromUser: false, text: passages.joined(separator: " "), replyTurnID: "t1")]
        chat.read("t1", store: store, key: key)
        await until("three sentences fail in a row") { source.requests.count == 4 }
        await settle()
        XCTAssertEqual(source.requests, Array(passages.prefix(4)), "no further request")
        XCTAssertTrue(chat.speaking)
        XCTAssertGreaterThan(player.unplayed, 0, "queued audio is not cut")
        player.playAll()
        await until("the reply ends after the queued audio") { !chat.speaking }
        XCTAssertEqual(store.errors[key], UnspokenReply.rest(begun: true, ChatError("Made-up failure.")))
        chat.disconnect()
    }

    func testStopInTheGapAfterAFailedSentenceEndsEverything() async {
        let ends: [(String, @MainActor (PhoneVoiceChat) -> Void)] = [
            ("stop", { $0.stopReading() }),
            ("question", { $0.voice.onUtterance?("A new question") }),
            ("disconnect", { $0.disconnect() })
        ]
        for (name, end) in ends {
            let source = MadeUpSource([Self.sentences[1]: [.fails], Self.sentences[2]: [.held(frames: 100)]]), player = MadeUpPlayer()
            let (chat, store) = makeChat(source, player)
            chat.read("t1", store: store, key: key)
            await until("\(name): sentence 3 is requested") { source.isHolding }
            player.playAll() // Sentence 1 ends; silence begins.
            await settle()
            XCTAssertTrue(chat.playbackLive, "\(name): the microphone stays closed in the gap")
            end(chat)
            XCTAssertFalse(chat.speaking, name)
            XCTAssertFalse(chat.playbackLive, name)
            source.release() // The answer arrives late.
            await settle()
            XCTAssertEqual(player.order, [1000], "\(name): no late audio")
            chat.disconnect()
        }
    }

    func testASentenceThatBreaksOffIsNotSpokenTwice() async {
        let source = MadeUpSource([Self.sentences[1]: [.breaksOff]]), player = MadeUpPlayer()
        var failures = 0
        let run = speak(Self.sentences, makeOutput(source, player), failed: { failures += 1 })
        await until("sentence 3 is spoken") { player.order == [1000, 2000, 3000] }
        await settle()
        player.playAll()
        if case .success = await outcome(run, source) { XCTFail("the broken sentence must be reported") }
        XCTAssertEqual(source.requests, Self.sentences)
        XCTAssertEqual(failures, 1)
    }

    func testALostConnectionEndsTheReplyWithAnError() async {
        let passages = (1...6).map { "\($0) is here." }
        let source = MadeUpSource(Dictionary(uniqueKeysWithValues: passages.map { ($0, [.fails]) }))
        let run = speak(passages, makeOutput(source, MadeUpPlayer()))
        if case .success = await outcome(run, source) { XCTFail("the user must see that speech failed") }
        XCTAssertEqual(source.requests, Array(passages.prefix(3)), "not one try per sentence")
    }

    func testABrokenPlayerEndsTheReplyAtOnce() async {
        let source = MadeUpSource([:]), player = MadeUpPlayer()
        player.broken = true
        let run = speak(Self.sentences, makeOutput(source, player))
        if case .success = await outcome(run, source) { XCTFail("the user must see that speech failed") }
        XCTAssertEqual(source.requests, [Self.sentences[0]])
    }

    func testTextWithoutAWordIsNotRequested() async throws {
        let source = MadeUpSource([:]), player = MadeUpPlayer()
        let run = speak([Self.sentences[0], "---", Self.sentences[2]], makeOutput(source, player))
        await until("both sentences are spoken") { player.order == [1000, 3000] }
        await settle()
        player.playAll()
        try await outcome(run, source).get()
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
