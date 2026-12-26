import os
import XCTest
@testable import Trusty

/// Why: #14217: a part that is not spoken must not end the reply, and a server that is away must not hold it up.
/// What: refused parts, lost connections, time-outs, a broken player, and Stop in the gaps they leave.
/// Test: the methods below.
@MainActor final class PhoneSpeechFailureTests: PhoneSpeechTestCase {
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
}
