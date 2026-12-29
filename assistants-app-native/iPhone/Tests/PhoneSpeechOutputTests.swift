import os
import XCTest
@testable import Trusty

/// Why: #14217: a spoken reply stopped after its first sentence.
/// What: drives `PhoneSpeechOutput`, and `PhoneVoiceChat` on top of it, with a made-up source and player.
/// The slow answer is held until the test releases it, so a passing test waits for no real time.
/// A condition that is never met fails after five seconds; no test waits without end.
/// Test: the methods below.
@MainActor final class PhoneSpeechOutputTests: PhoneSpeechTestCase {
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
