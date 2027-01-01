import Foundation
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

/// Why: an answer without a voice must say so and offer one clear step, and nothing may speak by itself.
/// What: the messages and buttons of the conversation when Marin fails. The package's events are played by hand;
/// `JoinedVoiceTests` has the whole way. The waits are short, so that a missing rule fails and does not hang.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct VoiceRetryTests {
    private let service = FakeConversation(), replies = FakeReplies()
    private let suite = "retry-" + UUID().uuidString

    private func soon(_ ready: @MainActor () -> Bool) async -> Bool {
        let end = ContinuousClock.now + .seconds(10)
        while !ready(), ContinuousClock.now < end { await Task.yield() }
        return ready()
    }
    private func settle() async { for _ in 0..<50 { await Task.yield() } }
    private func say(_ words: String) { service.stream.send(.turn(VoiceTurn(text: words))) }
    private func open(_ model: ConversationModel, starts: Int) async throws {
        let hasStarted = await soon { service.stream.starts == starts }
        try #require(hasStarted)
        service.stream.send(.microphone(isOpen: true))
        service.stream.send(.listening)
        try await until { model.activity == .listening }
    }
    private func listening() async throws -> ConversationModel {
        let defaults = try #require(UserDefaults(suiteName: suite))
        let model = ConversationModel(service: service, replies: replies,
                                      voice: AnswerVoice(apple: FakeApple(), marin: { _, _, _ in }), defaults: defaults)
        model.marin.isOn = true
        model.start()
        try await open(model, starts: 1)
        return model
    }
    /// One turn whose answer the voice has as one part.
    private func ask(_ model: ConversationModel, _ words: String) async throws {
        say(words)
        let hasAnswer = await soon { service.whole.last == "re: \(words)" && !model.isAnswering }
        try #require(hasAnswer)
    }
    private func fail(_ reason: SpeechPartFailure.Reason, afterSound: Bool = false, end: ReplyOutcome.End = .finished) {
        if afterSound { service.stream.send(.speaking) }
        service.stream.send(.replyPartFailed(.init(text: "", reason: reason)))
        service.stream.send(.replyEnded(.init(end: end, failedParts: 1)))
        if afterSound { service.stream.send(.listening) }
    }
    private func end(_ model: ConversationModel) async {
        await model.stop()
        UserDefaults().removePersistentDomain(forName: suite)
    }

    @Test(arguments: [MarinProblem.refused, .busy, .late, .unreachable, .broken])
    func aSilentAnswerGivesTheReasonAndRetry(problem: MarinProblem) async throws {
        let model = try await listening()
        try await ask(model, "one")
        fail(.failed(.init(problem)))
        #expect(await soon { !model.notices.isEmpty })
        #expect(model.notices.map(\.text) == ["Marin did not speak this answer. \(problem.localizedDescription)"])
        #expect(model.notices.map(\.again?.title) == ["Retry"])
        await settle()
        #expect(service.spoken == ["re: one"], "nothing repeats by itself")
        #expect(model.messages.map(\.text) == ["one", "re: one"])
        #expect(model.microphone.state == .open && model.activity == .listening && !model.isPreparingVoice)
        await end(model)
    }

    @Test func aTapOnRetryAsksTheVoiceOnceAndNotTheAssistant() async throws {
        let model = try await listening()
        try await ask(model, "one")
        fail(.failed(.init(MarinProblem.refused)))
        #expect(await soon { !model.notices.isEmpty })
        let notice = try #require(model.notices.first)
        await model.speakAgain(notice)
        await model.speakAgain(notice)
        #expect(service.whole == ["re: one", "re: one"])
        #expect(replies.sent == ["one"])
        #expect(model.messages.count == 2 && model.notices.isEmpty)
        #expect(model.isPreparingVoice)
        fail(.noAudio)
        #expect(await soon { model.notices.map(\.again?.title) == ["Retry"] }, "a second failure offers it again")
        await end(model)
    }

    @Test func aNewQuestionTakesThePlaceOfTheAnswerThatWaits() async throws {
        let model = try await listening()
        try await ask(model, "one")
        fail(.failed(.init(MarinProblem.late)))
        #expect(await soon { !model.notices.isEmpty })
        let notice = try #require(model.notices.first)
        try await ask(model, "two")
        #expect(model.notices.map(\.text) == [notice.text], "it stays until it is dismissed")
        #expect(model.notices.allSatisfy { $0.again == nil })
        #expect(model.messages.map(\.isReplaced) == [false, true, false, false])
        await model.speakAgain(notice)
        #expect(service.whole == ["re: one", "re: two"])
        await end(model)
    }

    @Test(arguments: [SpeechPartFailure.Reason.failed(.init(AnswerVoice.PartNotSpoken())), .timedOut])
    func aBreakOffersToPlayFromTheStart(reason: SpeechPartFailure.Reason) async throws {
        let model = try await listening()
        try await ask(model, "one")
        service.stream.send(.speaking)
        service.stream.send(.replyPartFailed(.init(text: "", reason: reason)))
        #expect(await soon { model.messages.contains(where: \.isPartlySpoken) })
        #expect(model.notices.isEmpty, "what came before the break still sounds")
        service.stream.send(.replyEnded(.init(end: .finished, failedParts: 1)))
        service.stream.send(.listening)
        #expect(await soon { !model.notices.isEmpty })
        #expect(model.notices.map(\.text) == ["The voice stopped before the end of this answer."])
        let notice = try #require(model.notices.first)
        #expect(notice.again?.title == "Play from the start")
        #expect(model.messages.map(\.isPartlySpoken) == [false, true])
        #expect(Message.partNote == "Part was not spoken. Read it above.")
        #expect(service.whole.count == 1)
        await model.speakAgain(notice)
        #expect(service.whole == ["re: one", "re: one"])
        #expect(model.messages.map(\.isPartlySpoken) == [false, false])
        #expect(replies.sent == ["one"])
        await end(model)
    }

    @Test func aFailedPlayerOffersToPlayFromTheStart() async throws {
        let model = try await listening()
        try await ask(model, "one")
        service.stream.send(.speaking)
        service.stream.send(.replyEnded(.init(end: .playbackFailed(.init(Refusal())))))
        service.stream.send(.listening)
        #expect(await soon { !model.notices.isEmpty })
        #expect(model.notices.map(\.text) == ["The reply stopped: Refused"])
        #expect(model.notices.map(\.again?.title) == ["Play from the start"])
        await end(model)
    }

    /// The user went on or stopped it, so nothing is offered.
    @Test(arguments: [ReplyOutcome.End.stopped, .interruptedByUser])
    func anAnswerThatTheUserEndedOffersNothing(by cause: ReplyOutcome.End) async throws {
        let model = try await listening()
        try await ask(model, "one")
        fail(.failed(.init(AnswerVoice.PartNotSpoken())), afterSound: true, end: cause)
        #expect(await soon { model.messages.contains(where: \.isPartlySpoken) && model.activity == .listening })
        await settle()
        #expect(model.notices.isEmpty)
        await end(model)
    }

    /// FakeReplies puts four letters before it. 413 is the same answer from the Mac.
    @Test func aTooLongAnswerIsForTheScreenAndHasNoButton() async throws {
        let model = try await listening()
        let long = String(repeating: "a", count: 9_000)
        say(long)
        #expect(await soon { !model.notices.isEmpty })
        #expect(model.notices.map(\.text) == ["This answer is too long for Marin. Read it on the screen."])
        #expect(model.notices.allSatisfy { $0.again == nil })
        #expect(service.spoken.isEmpty, "no other voice reads it")
        #expect(model.messages.last?.text == "re: " + long)
        try await ask(model, "two")
        fail(.failed(.init(MarinProblem.tooLong)))
        await settle()
        #expect(model.notices.count == 1 && model.notices.allSatisfy { $0.again == nil })
        try await ask(model, "three")
        await end(model)
    }

    @Test func anEndedSessionEndsListeningAndRetryStartsAgain() async throws {
        let model = try await listening()
        try await ask(model, "one")
        service.stream.send(.text("half a turn"))
        fail(.failed(.init(MarinProblem.sessionEnded)))
        #expect(await soon { model.microphone.state == .closed })
        #expect(model.drafts.map(\.text) == ["half a turn"])
        #expect(model.notices.count == 1)
        let notice = try #require(model.notices.first)
        #expect(notice.again?.title == "Retry")
        await model.speakAgain(notice)
        try await open(model, starts: 2)
        #expect(await soon { service.whole == ["re: one", "re: one"] })
        #expect(replies.sent == ["one"])
        await end(model)
    }

    // MARK: From another tab

    /// The session ended during an answer, so the button starts the conversation again.
    private func endedSession(_ dictation: FakeDictation, _ meeting: FakeMeeting) async throws -> (AppModel, Notice) {
        let store = temporaryStore(), defaults = try #require(UserDefaults(suiteName: suite))
        try store.confirmNotice()
        let app = AppModel(dictation: dictation, conversation: service, replies: replies,
                           voice: AnswerVoice(apple: FakeApple(), marin: { _, _, _ in }),
                           meeting: MeetingModel(service: meeting, store: store, player: FakePlayer()),
                           route: AudioRoute(center: NotificationCenter(), read: { "Input: A. Output: B." }), language: "German",
                           defaults: defaults)
        app.mode = .conversation
        app.conversation.marin.isOn = true
        app.conversation.start()
        try await open(app.conversation, starts: 1)
        try await ask(app.conversation, "one")
        fail(.failed(.init(MarinProblem.sessionEnded)))
        #expect(await soon { app.conversation.microphone.state == .closed })
        return (app, try #require(app.notices.first))
    }

    @Test func retryFromAnotherTabShowsTheConversation() async throws {
        let dictation = FakeDictation()
        dictation.stream.ended = .ended(.init(text: "call me", error: nil, isComplete: true, releaseError: nil))
        let (app, notice) = try await endedSession(dictation, FakeMeeting())
        app.mode = .dictation
        app.dictation.start()
        try await until { dictation.stream.starts == 1 }
        dictation.stream.send(.microphone(isOpen: true))
        dictation.stream.send(.text("call me"))
        try await until { app.dictation.text == "call me" }
        #expect(app.notices.map(\.id) == [notice.id])
        await app.speakAgain(notice)
        #expect(app.mode == .conversation, "its Stop must be on the screen")
        try await open(app.conversation, starts: 2)
        #expect(app.dictation.microphone.state == .closed)
        #expect(app.dictation.text == "call me")
        #expect(await soon { service.whole == ["re: one", "re: one"] })
        #expect(app.conversation.microphone.state == .open)
        await end(app.conversation)
    }

    /// A page covers the tabs, and the Stop of the conversation is in one of them.
    @Test(arguments: [[AppModel.Page.mac], [.about, .audioLog], [.transcript("x")]])
    func retryClosesAnOpenedPage(pages: [AppModel.Page]) async throws {
        let (app, notice) = try await endedSession(FakeDictation(), FakeMeeting())
        app.pages = pages
        await app.speakAgain(Notice("without a button"))
        #expect(app.pages == pages)
        await app.speakAgain(notice)
        #expect(app.pages.isEmpty)
        try await open(app.conversation, starts: 2)
        await end(app.conversation)
    }

    @Test func retryDoesNotEndAMeeting() async throws {
        let meeting = FakeMeeting()
        let (app, notice) = try await endedSession(FakeDictation(), meeting)
        app.mode = .meetings
        app.meeting.start()
        try await until { meeting.stream.starts == 1 }
        meeting.stream.send(.opened)
        try await until { app.meeting.microphone.state == .open }
        await app.speakAgain(notice)
        await settle()
        #expect(app.meeting.microphone.state == .open)
        #expect(meeting.stream.stops == 0 && service.stream.starts == 1)
        #expect(app.conversation.notices.map(\.text) == [MeetingIsRunning().localizedDescription])
        let later = try #require(app.conversation.notices.first)
        #expect(later.again?.title == "Retry", "it works after the meeting")
        await app.meeting.stop()
        await app.speakAgain(later)
        try await open(app.conversation, starts: 2)
        #expect(await soon { service.whole == ["re: one", "re: one"] })
        await end(app.conversation)
    }

    /// Without a microphone the button would open it, and after a Stop nobody expects that.
    @Test func aStopTakesTheButtonAway() async throws {
        let model = try await listening()
        try await ask(model, "one")
        fail(.failed(.init(MarinProblem.refused)))
        #expect(await soon { model.notices.first?.again != nil })
        let notice = try #require(model.notices.first)
        await model.stop()
        #expect(model.notices.count == 1 && model.notices.first?.again == nil)
        await model.speakAgain(notice)
        await settle()
        #expect(service.stream.starts == 1 && service.whole.count == 1)
        await end(model)
    }

    @Test func theLineNamesTheVoiceThatSpeaks() async throws {
        let model = try await listening()
        try await ask(model, "one")
        service.stream.send(.speaking)
        try await until { model.activity == .speaking }
        model.marin.isOn = false
        #expect(model.speaksWithMarin, "a change counts from the next answer on")
        service.stream.send(.replyEnded(.init(end: .finished)))
        service.stream.send(.listening)
        #expect(await soon { !model.speaksWithMarin })
        say("two")
        #expect(await soon { service.spoken.last == "re: two" })
        #expect(service.whole == ["re: one"])
        model.marin.isOn = true
        #expect(!model.speaksWithMarin, "the Apple voice still has the answer")
        await end(model)
    }
}
