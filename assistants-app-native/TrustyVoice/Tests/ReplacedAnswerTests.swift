import Foundation
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

/// Why: the answer to an old question must not be spoken once the user has corrected it.
/// What: a finished turn with words that comes before the answer is heard, and a bare "yes" or a decline, which replace nothing. The
/// package's half is `aCorrectionBeforeTheAnswerReplacesIt`. The waits are short, so that a missing rule fails and does not hang.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct ReplacedAnswerTests {
    private let service = FakeConversation()
    private let replies = FakeReplies()

    /// Waits up to 10 s.
    private func soon(_ ready: @MainActor () -> Bool) async -> Bool {
        let end = ContinuousClock.now + .seconds(10)
        while !ready(), ContinuousClock.now < end { await Task.yield() }
        return ready()
    }
    private func settle() async { for _ in 0..<50 { await Task.yield() } }

    private func listening(to replies: any ReplySource) async throws -> ConversationModel {
        let model = ConversationModel(service: service, replies: replies)
        model.start()
        try await until { service.stream.starts == 1 }
        service.stream.send(.microphone(isOpen: true))
        service.stream.send(.listening)
        try await until { model.activity == .listening }
        return model
    }
    private func say(_ words: String, isDoubtful: Bool = false) {
        service.stream.send(.turn(VoiceTurn(text: words, mayBeEcho: isDoubtful)))
    }

    @Test func onlyTheAnswerToTheNewestTurnIsSpoken() async throws {
        replies.isHeld = true
        let model = try await listening(to: replies)
        for words in ["one", "two", "three"] { say(words) }
        try await until { model.waiting.count == 2 && replies.sent == ["one"] }
        await settle()
        #expect(replies.sent == ["one"], "the next one waits for the answer")
        replies.isHeld = false
        #expect(await soon { service.spoken == ["re: three"] })
        #expect(replies.sent == ["one", "two", "three"])
        #expect(model.messages.map(\.text) == ["one", "re: one", "two", "re: two", "three", "re: three"])
        #expect(model.messages.map(\.isReplaced) == [false, true, false, true, false, false])
        #expect(model.drafts.isEmpty && model.waiting.isEmpty && model.notices.isEmpty)
        await model.stop()
    }

    /// The voice has the answer, and nothing of it was heard. Nothing is sent until the voice has let go of it.
    @Test func aTurnEndsAnAnswerThatHasNotBegun() async throws {
        let model = try await listening(to: replies)
        say("one")
        try await until { service.spoken == ["re: one"] && !model.isAnswering }
        service.stream.send(.text("tw"))
        say("two")
        #expect(await soon { service.silenced == 1 })
        await settle()
        #expect(replies.sent == ["one"])
        service.stream.send(.replyEnded(.init(end: .stopped)))
        #expect(await soon { service.spoken == ["re: one", "re: two"] })
        #expect(replies.sent == ["one", "two"])
        #expect(service.silenced == 1, "the new answer is left alone")
        #expect(model.messages.map(\.isReplaced) == [false, true, false, false])
        await model.stop()
    }

    /// The package ended the answer itself.
    @Test func aReplacedAnswerSaysSo() async throws {
        let model = try await listening(to: replies)
        say("one")
        try await until { service.spoken == ["re: one"] && !model.isAnswering }
        service.stream.send(.replyEnded(.init(end: .replaced)))
        say("two")
        try await until { service.spoken == ["re: one", "re: two"] }
        #expect(model.messages.map(\.isReplaced) == [false, true, false, false])
        #expect(service.silenced == 0 && model.notices.isEmpty)
        #expect(Message.replacedNote == "Not spoken, because you went on. An action already started for it is not undone.")
        await model.stop()
    }

    @Test func soundAndDoubtfulWordsChangeNothing() async throws {
        replies.isHeld = true
        let model = try await listening(to: replies)
        say("one")
        try await until { replies.sent == ["one"] }
        service.stream.send(.text("re"))
        service.stream.send(.text(""))
        say("re one", isDoubtful: true)
        try await until { model.drafts.count == 1 }
        replies.isHeld = false
        try await until { service.spoken == ["re: one"] && !model.isAnswering }
        say("one", isDoubtful: true)
        try await until { model.drafts.count == 2 }
        await settle()
        #expect(service.silenced == 0)
        #expect(model.messages.map(\.isReplaced) == [false, false])
        #expect(replies.sent == ["one"])
        await model.stop()
    }

    /// A tap on Send is no new speech, so the answer before it is still spoken.
    @Test func aTappedCardWaitsUntilTheAnswerWasHeard() async throws {
        replies.isHeld = true
        let model = try await listening(to: replies)
        say("card", isDoubtful: true)
        say("one")
        try await until { model.drafts.count == 1 && replies.sent == ["one"] }
        let sending = Task { await model.send(model.drafts[0].id) }
        try await until { model.waiting.count == 1 }
        replies.isHeld = false
        try await until { service.spoken == ["re: one"] }
        await sending.value
        #expect(replies.sent == ["one"])
        service.stream.send(.replyEnded(.init(end: .finished)))
        try await until { service.spoken == ["re: one", "re: card"] }
        await model.stop()
    }

    /// The Mac still works on the first turn when the second one is complete.
    @Test func theMacGetsEachTurnOnceInOneChat() async throws {
        let rig = Rig()
        await rig.pair()
        guard case .json(let status, let receipt)? = rig.mac[FakeMac.turnPath] else { Issue.record("no receipt"); return }
        rig.mac[FakeMac.turnPath] = .late(status, receipt)
        let model = try await listening(to: AssistantReplies(link: rig.link))
        say("one")
        try await until { rig.mac.count(FakeMac.turnPath) == 1 }
        rig.mac[FakeMac.turnPath] = .json(status, receipt)
        say("two")
        try await until { model.waiting.count == 1 }
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(await soon { model.messages.count == 4 && !service.spoken.isEmpty })
        let routes = rig.mac.requests.map(\.route).filter { [FakeMac.turnPath, FakeMac.streamPath, FakeMac.cancelPath].contains($0) }
        #expect(routes == [FakeMac.turnPath, FakeMac.streamPath, FakeMac.turnPath, FakeMac.streamPath], "nothing is cancelled")
        let posts = rig.mac.requests.filter { $0.route == FakeMac.turnPath }
            .compactMap { try? JSONDecoder().decode([String: String].self, from: $0.body) }
        #expect(posts.map { $0["text"] } == ["one", "two"])
        #expect(posts.map { $0["thread_id"] } == [FakeMac.thread, FakeMac.thread])
        #expect(service.spoken.count == 1)
        await model.stop()
    }

    /// The user goes on while the app hands the answer to the voice.
    @Test func aTurnDuringTheSpeakCallEndsThatAnswerOnce() async throws {
        service.isSpeakHeld = true
        let model = try await listening(to: replies)
        say("one")
        try await until { service.spoken == ["re: one"] }
        say("two")
        try await until { model.waiting.count == 1 }
        await settle()
        #expect(service.silenced == 0, "the voice may not have it yet")
        service.isSpeakHeld = false
        #expect(await soon { service.silenced == 1 && !model.isAnswering })
        #expect(replies.sent == ["one"])
        service.stream.send(.replyEnded(.init(end: .stopped)))
        #expect(await soon { service.spoken == ["re: one", "re: two"] })
        await settle()
        #expect(replies.sent == ["one", "two"])
        #expect(service.silenced == 1)
        #expect(model.messages.map(\.isReplaced) == [false, true, false, false])
        #expect(model.drafts.isEmpty && model.waiting.isEmpty)
        await model.stop()
    }

    // MARK: A "yes" before the answer

    private static let early = "Not sent: said before the question"

    /// It is no reply to an answer that was not heard yet.
    @Test(arguments: ["Yes.", "yes please", "No pa-3f9c0a12be."])
    func aYesOrADeclineBeforeTheAnswerIsHeldAndTheAnswerIsSpoken(words: String) async throws {
        replies.isHeld = true
        let model = try await listening(to: replies)
        say("one")
        try await until { replies.sent == ["one"] }
        say(words)
        try await until { model.drafts.count + model.waiting.count == 1 }
        replies.isHeld = false
        #expect(await soon { !service.spoken.isEmpty })
        await settle()
        #expect(service.spoken == ["re: one"])
        #expect(service.silenced == 0)
        #expect(replies.sent == ["one"])
        #expect(model.messages.map(\.isReplaced) == [false, false])
        #expect(model.drafts.map(\.text) == [words])
        #expect(model.drafts.map(\.refusal) == [Self.early])
        #expect(model.notices.isEmpty)
        await model.stop()
    }

    @Test(arguments: [false, true])
    func aYesLeavesAnAnswerThatTheVoiceHas(duringTheCall: Bool) async throws {
        service.isSpeakHeld = duringTheCall
        let model = try await listening(to: replies)
        say("one")
        try await until { service.spoken == ["re: one"] && model.isAnswering == duringTheCall }
        say("Yes")
        try await until { model.drafts.count + model.waiting.count == 1 }
        service.isSpeakHeld = false
        try await until { !model.isAnswering }
        await settle()
        #expect(service.silenced == 0)
        for event in [.speaking, .replyEnded(.init(end: .finished)), .listening] as [ConversationEvent] { service.stream.send(event) }
        await settle()
        #expect(replies.sent == ["one"], "also not after the answer")
        #expect(service.spoken == ["re: one"])
        #expect(model.messages.map(\.isReplaced) == [false, false])
        #expect(model.drafts.map(\.refusal) == [Self.early])
        await model.stop()
    }

    @Test func aYesWithMoreWordsReplacesTheAnswerAlsoAfterABareYes() async throws {
        replies.isHeld = true
        let model = try await listening(to: replies)
        say("one")
        try await until { replies.sent == ["one"] }
        say("Yes")
        say("Yes, and also milk")
        try await until { model.drafts.count + model.waiting.count == 2 }
        replies.isHeld = false
        #expect(await soon { service.spoken == ["re: Yes, and also milk"] })
        await settle()
        #expect(replies.sent == ["one", "Yes, and also milk"])
        #expect(model.messages.map(\.isReplaced) == [false, true, false, false])
        #expect(model.drafts.map(\.text) == ["Yes"])
        #expect(model.waiting.isEmpty)
        await model.stop()
    }

    /// The user has heard something of the answer, so nothing is new here. `speak` may not have returned yet.
    @Test(arguments: [false, true], [ReplyOutcome.End.finished, .interruptedByUser])
    func aYesAfterTheAnswerHasBegunGoesOnAsBefore(duringTheCall: Bool, end: ReplyOutcome.End) async throws {
        service.isSpeakHeld = duringTheCall
        let model = try await listening(to: replies)
        say("one")
        try await until { service.spoken == ["re: one"] && model.isAnswering == duringTheCall }
        for event in [.speaking, .replyEnded(.init(end: end)), .listening] as [ConversationEvent] { service.stream.send(event) }
        say("Yes")
        try await until { model.drafts.count + model.waiting.count == 1 || replies.sent.count == 2 }
        service.isSpeakHeld = false
        #expect(await soon { replies.sent == ["one", "Yes"] }, "the link refuses it, not the model")
        #expect(model.drafts.isEmpty)
        #expect(model.messages.first { $0.author == .reply }?.isReplaced == false)
        await model.stop()
    }

    @Test func aTapOnTheEarlyYesSendsNothing() async throws {
        let rig = Rig()
        await rig.pair()
        guard case .json(let status, let receipt)? = rig.mac[FakeMac.turnPath] else { Issue.record("no receipt"); return }
        rig.mac[FakeMac.turnPath] = .late(status, receipt)
        let model = try await listening(to: AssistantReplies(link: rig.link))
        say("one")
        try await until { rig.mac.count(FakeMac.turnPath) == 1 }
        say("Yes.")
        try await until { model.drafts.count + model.waiting.count == 1 }
        #expect(await soon { service.spoken == ["It is noon."] })
        #expect(model.drafts.map(\.refusal) == [Self.early])
        service.stream.send(.replyEnded(.init(end: .finished)))
        await settle()
        if let card = model.drafts.first { await model.send(card.id) }
        #expect(model.drafts.map(\.refusal) == [LinkError.approval.localizedDescription])
        #expect(model.drafts.map(\.wasSent) == [false])
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        await model.stop()
    }

    enum Loss: CaseIterable { case stopped, locked, unpaired }

    @Test(arguments: Loss.allCases)
    func aYesIsKeptWhenTheWaitForTheAnswerEnds(loss: Loss) async throws {
        let rig = Rig()
        await rig.pair()
        rig.mac[FakeMac.streamPath] = .silence
        let model = try await listening(to: AssistantReplies(link: rig.link))
        say("one")
        try await until { rig.mac.count(FakeMac.streamPath) == 1 }
        say("Yes.")
        try await until { model.drafts.count + model.waiting.count == 1 }
        switch loss {
        case .stopped: await model.stop()
        case .locked: rig.link.lock()
        case .unpaired: rig.link.unpair()
        }
        try await until { !model.microphone.state.isRunning && !model.isAnswering }
        await settle()
        #expect(model.drafts.map(\.text) == ["one", "Yes."])
        #expect(model.drafts.map(\.wasSent) == [true, false])
        #expect(model.drafts.map(\.refusal) == [nil, Self.early])
        #expect(model.waiting.isEmpty && model.messages.isEmpty)
        #expect(rig.mac.count(FakeMac.turnPath) == 1)
        #expect(service.spoken.isEmpty)
    }
}
