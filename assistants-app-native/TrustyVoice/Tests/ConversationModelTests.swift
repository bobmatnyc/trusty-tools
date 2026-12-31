import Foundation
import Testing
import TrustyVoiceKit
@testable import TrustyVoice

@MainActor @Suite(.timeLimit(.minutes(1)))
struct ConversationModelTests {
    private let service = FakeConversation()
    private let replies = FakeReplies()
    private let model: ConversationModel

    init() { model = ConversationModel(service: service, replies: replies) }

    private func listen() async throws {
        let starts = service.stream.starts
        model.start()
        try await until { service.stream.starts > starts }
        service.stream.send(.microphone(isOpen: true))
        service.stream.send(.listening)
        try await until { model.activity == .listening }
        #expect(model.microphone.state == .open)
    }

    @Test func theMicrophoneShowsBeforeItListensAndUntilTheOutcome() async throws {
        model.start()
        try await until { service.stream.starts == 1 }
        service.stream.send(.microphone(isOpen: true))
        try await until { model.microphone.state == .open }
        #expect(model.activity == .idle, "no audio yet")
        service.stream.send(.microphone(isOpen: false))
        service.stream.send(.text("call"))
        try await until { model.liveText == "call" }
        #expect(model.microphone.state == .open, "only the outcome closes it")
        service.stream.finish(.ended(.init(releaseError: .listening(.microphoneDidNotStop))))
        try await until { !model.microphone.state.isRunning }
        #expect(model.microphone.state == .uncertain)
    }

    private func turn(_ text: String, echo: Bool = false, repeats: Bool = false, complete: Bool = true) -> ConversationEvent {
        .turn(VoiceTurn(text: text, mayBeEcho: echo, repeatsReply: repeats, isComplete: complete))
    }

    private func replyEnded(_ end: ReplyOutcome.End = .finished) -> ConversationEvent {
        .replyEnded(.init(end: end, failedParts: 0))
    }

    /// Lets work that should not happen happen.
    private func settle() async { for _ in 0..<50 { await Task.yield() } }

    /// Every kind of turn, two whole reply cycles, a stop and a new start: each certain turn is sent once without
    /// a tap, and no other turn reaches the reply source or the voice.
    @Test func eachCertainTurnIsSentOnceAndNoOther() async throws {
        try await listen()
        let turns = [turn("yes"), turn("echo", echo: true), turn("again", repeats: true), turn("cut", complete: false)]
        for event in turns { service.stream.send(event) }
        try await until { service.spoken == ["re: yes"] }
        for event in [.speaking, .replyPaused, .replyResumed, replyEnded(), .listening, turn("send it")] as [ConversationEvent] {
            service.stream.send(event)
        }
        try await until { service.spoken == ["re: yes", "re: send it"] }
        for event in [.speaking, replyEnded(), .listening, .text("half a turn")] as [ConversationEvent] {
            service.stream.send(event)
        }
        try await until { model.liveText == "half a turn" }
        await model.stop()
        try await listen()
        await settle()
        await model.stop()
        #expect(model.drafts.map(\.text) == ["echo", "again", "cut", "half a turn"])
        #expect(replies.sent == ["yes", "send it"])
        #expect(service.spoken == ["re: yes", "re: send it"])
        #expect(model.messages.map(\.text) == ["yes", "re: yes", "send it", "re: send it"])
        #expect(service.stream.starts == 2, "one start is enough for many turns")
    }

    @Test func aHeldTurnShowsWhyItIsHeld() async throws {
        try await listen()
        for event in [turn("one", echo: true, repeats: true), turn("two", echo: true), turn("three", repeats: true),
                      turn("four", complete: false)] {
            service.stream.send(event)
        }
        try await until { model.drafts.count == 4 }
        #expect(model.drafts.map(\.mayBeEcho) == [true, true, false, false])
        #expect(model.drafts.map(\.repeatsReply) == [true, false, true, false])
        #expect(model.drafts.map(\.isComplete) == [true, true, true, false])
        #expect(replies.sent.isEmpty)
        model.discard(model.drafts[0].id)
        #expect(model.drafts.map(\.text) == ["two", "three", "four"])
        await model.stop()
    }

    @Test func turnsAreAnsweredInOrderOneAtATime() async throws {
        replies.isHeld = true
        try await listen()
        service.stream.send(turn("one"))
        try await until { replies.sent == ["one"] }
        await settle()
        #expect(model.isAnswering)
        replies.isHeld = false
        try await until { service.spoken == ["re: one"] }
        for (words, end) in [("two", .finished), ("three", .interruptedByUser)] as [(String, ReplyOutcome.End)] {
            for event in [.speaking, replyEnded(end), .listening, turn(words)] as [ConversationEvent] { service.stream.send(event) }
            try await until { service.spoken.last == "re: \(words)" }
        }
        service.stream.send(replyEnded())
        await settle()
        #expect(replies.sent == ["one", "two", "three"])
        #expect(model.messages.map(\.text) == ["one", "re: one", "two", "re: two", "three", "re: three"])
        #expect(model.drafts.isEmpty)
        #expect(model.waiting.isEmpty)
        await model.stop()
    }

    @Test func wordsSpokenOverAReplyAreTheNextTurn() async throws {
        try await listen()
        service.stream.send(turn("one"))
        try await until { service.spoken == ["re: one"] }
        for event in [.speaking, .replyPaused, replyEnded(.interruptedByUser), .listening, .text("two"), turn("two")] as [ConversationEvent] {
            service.stream.send(event)
        }
        try await until { service.spoken == ["re: one", "re: two"] }
        #expect(replies.sent == ["one", "two"])
        #expect(model.microphone.state == .open)
        await model.stop()
    }

    /// The first answer never comes in its run. Stop gives up on it, so the next run is free at once. When the
    /// answer comes after all, it is ignored.
    @Test func stopKeepsTheWaitingTurnsAsCardsAndFreesTheQueue() async throws {
        replies.isHeld = true
        replies.holdsOnly = ["one"]
        try await listen()
        for event in [turn("one"), turn("two"), turn("three"), .text("half")] { service.stream.send(event) }
        try await until { model.liveText == "half" && replies.sent == ["one"] }
        await model.stop()
        #expect(model.drafts.map(\.text) == ["one", "two", "three", "half"])
        #expect(model.drafts.map(\.wasSent) == [true, false, false, false])
        #expect(model.waiting.isEmpty)
        #expect(!model.isAnswering)
        try await until { replies.cancelled == ["one"] }
        try await listen()
        service.stream.send(turn("four"))
        try await until { service.spoken == ["re: four"] }
        replies.isHeld = false
        await settle()
        #expect(service.spoken == ["re: four"])
        service.stream.send(replyEnded())
        await settle()
        #expect(replies.sent == ["one", "four"])
        #expect(model.messages.map(\.text) == ["four", "re: four"])
        #expect(model.drafts.map(\.text) == ["one", "two", "three", "half"])
        await model.stop()
    }

    @Test func anAnswerThatNeverComesIsGivenUpOn() async throws {
        let model = ConversationModel(service: service, replies: replies, answerLimit: .milliseconds(500))
        replies.isHeld = true
        replies.holdsOnly = ["one"]
        model.start()
        try await until { service.stream.starts == 1 }
        for event in [.microphone(isOpen: true), .listening, turn("one"), turn("two")] as [ConversationEvent] {
            service.stream.send(event)
        }
        try await until { service.spoken == ["re: two"] }
        try await until { replies.cancelled == ["one"] }
        replies.isHeld = false
        service.stream.send(replyEnded())
        await settle()
        #expect(replies.sent == ["one", "two"], "it is not sent again")
        #expect(service.spoken == ["re: two"])
        #expect(model.messages.map(\.text) == ["two", "re: two"])
        #expect(model.drafts.map(\.text) == ["one"])
        #expect(model.drafts.map(\.wasSent) == [true])
        #expect(model.notices.count == 1)
        await model.stop()
    }

    /// The device is lost while "one" is awaited, and `ended` has not come.
    private func loseTheDeviceWhileOneIsAwaited() async throws {
        replies.isHeld = true
        try await listen()
        for words in ["one", "two", "three"] { service.stream.send(turn(words)) }
        try await until { model.waiting.count == 2 && replies.sent == ["one"] }
        service.isLost = true
        replies.isHeld = false
        try await until { !model.isAnswering }
        await settle()
        #expect(model.microphone.state == .open, "the app does not know yet")
        #expect(replies.sent == ["one"])
        service.stream.finish(.ended(.init(error: .listening(.audioDeviceDisconnected))))
        try await until { model.microphone.state == .closed }
        await settle()
        #expect(replies.sent == ["one"])
        #expect(service.spoken.isEmpty)
    }

    @Test func anAnswerAfterALostDeviceSendsNoWaitingTurn() async throws {
        try await loseTheDeviceWhileOneIsAwaited()
        #expect(model.messages.map(\.text) == ["one", "re: one"])
        #expect(model.drafts.map(\.text) == ["two", "three"])
    }

    @Test func aFailedAnswerAfterALostDeviceSendsNoWaitingTurn() async throws {
        replies.refused = ["one"]
        try await loseTheDeviceWhileOneIsAwaited()
        #expect(model.messages.isEmpty)
        #expect(model.drafts.map(\.text) == ["one", "two", "three"])
    }

    /// The device is lost while the package waits for the last words, so the turn is complete.
    @Test func aCompleteTurnAfterALostDeviceIsHeld() async throws {
        try await listen()
        service.isLost = true
        service.stream.send(turn("late"))
        try await until { !model.drafts.isEmpty || !replies.sent.isEmpty }
        #expect(replies.sent.isEmpty)
        #expect(model.drafts.map(\.text) == ["late"])
        await model.stop()
    }

    /// The package can deliver a complete turn after Stop: one that waited for its last words.
    @Test func aTurnThatComesAfterStopIsHeld() async throws {
        try await listen()
        service.stream.ended = turn("late")
        await model.stop()
        #expect(model.drafts.map(\.text) == ["late"])
        #expect(replies.sent.isEmpty)
    }

    @Test func aFailedAnswerKeepsTheTurnAndTheNextOneIsAnswered() async throws {
        replies.isHeld = true
        replies.refused = ["one"]
        try await listen()
        service.stream.send(turn("one"))
        service.stream.send(turn("two"))
        try await until { model.waiting.count == 1 && replies.sent == ["one"] }
        let id = try #require(model.messages.first?.id)
        replies.isHeld = false
        try await until { service.spoken == ["re: two"] }
        service.stream.send(replyEnded())
        await settle()
        #expect(replies.sent == ["one", "two"])
        #expect(model.drafts.map(\.id) == [id], "it is the same turn")
        #expect(model.drafts.map(\.wasSent) == [true])
        #expect(model.messages.map(\.text) == ["two", "re: two"])
        #expect(model.notices.map(\.text) == ["Refused"])
        await model.stop()
    }

    @Test func aLostDeviceInMidWordLeavesOneCardAndSendsNothing() async throws {
        try await listen()
        for event in [.text("call the"), turn("call the gar", complete: false), .microphone(isOpen: false)] as [ConversationEvent] {
            service.stream.send(event)
        }
        service.stream.finish(.ended(.init(error: .listening(.audioDeviceDisconnected))))
        try await until { model.microphone.state == .closed }
        #expect(model.drafts.map(\.text) == ["call the gar"])
        #expect(model.drafts.map(\.isComplete) == [false])
        try await listen()
        await settle()
        #expect(replies.sent.isEmpty)
        await model.stop()
    }

    @Test func aLostDeviceDuringAReplySendsNoWaitingTurn() async throws {
        replies.isHeld = true
        try await listen()
        service.stream.send(turn("two", echo: true))
        service.stream.send(turn("one"))
        try await until { model.drafts.count == 1 && replies.sent == ["one"] }
        replies.isHeld = false
        try await until { service.spoken == ["re: one"] && !model.isAnswering }
        await model.send(model.drafts[0].id)
        #expect(model.waiting.count == 1, "a tapped card waits until the voice is free")
        service.stream.send(replyEnded(.conversationEnded))
        await settle()
        service.stream.finish(.ended(.init(error: .listening(.audioDeviceDisconnected))))
        try await until { model.microphone.state == .closed }
        #expect(replies.sent == ["one"])
        #expect(model.drafts.map(\.text) == ["two"])
    }

    @Test func aReplyThatCannotBeSpokenDoesNotHoldTheNextTurn() async throws {
        service.speakRefusal = Refusal()
        try await listen()
        service.stream.send(turn("one"))
        try await until { model.notices.count == 1 && !model.isAnswering }
        service.stream.send(turn("two"))
        try await until { model.notices.count == 2 && !model.isAnswering }
        #expect(replies.sent == ["one", "two"])
        #expect(model.drafts.isEmpty, "they were answered")
        #expect(model.notices.count == 2)
        await model.stop()
    }

    /// The app's own conversation; creating it opens nothing.
    @Test func theAppSetsTheRulesOfItsConversation() throws {
        let conversation = try #require(AppModel(locale: Locale(identifier: "en-US"), replies: replies).conversation.service as? VoiceConversation)
        #expect(conversation.turnSilence == ConversationModel.turnSilence)
        #expect(conversation.keepsReply("Yes."), "a turn that is not sent leaves the answer alone")
        #expect(conversation.keepsReply("No pa-3f9c0a12be."))
        #expect(!conversation.keepsReply("Yes, and also milk"))
        #expect(!conversation.keepsReply("No thanks."))
        #expect(ConversationModel.turnSilence > VoiceConversation.defaultTurnSilence)
        #expect(ConversationModel.turnSilence <= .milliseconds(2_500), "the limit that the package names")
    }

    @Test func aTapSendsTheEditedDraftOnceAndSpeaksTheReply() async throws {
        try await listen()
        service.stream.send(turn("call the garage", echo: true))
        service.stream.send(turn("tomorrow", echo: true))
        try await until { model.drafts.count == 2 }
        let id = model.drafts[0].id
        model.drafts[0].text = " call the bank "
        await model.send(id)
        await model.send(id)
        #expect(replies.sent == ["call the bank"])
        #expect(service.spoken == ["re: call the bank"])
        #expect(service.silenced == 1, "an earlier reply makes room")
        #expect(model.messages.map(\.text) == ["call the bank", "re: call the bank"])
        #expect(model.drafts.map(\.text) == ["tomorrow"])
        await model.stop()
    }

    @Test func withoutAConversationTheReplyIsShownOnly() async {
        model.drafts = [Draft(text: "one"), Draft(text: " ")]
        for draft in model.drafts { await model.send(draft.id) }
        #expect(replies.sent == ["one"])
        #expect(service.spoken.isEmpty)
        #expect(model.drafts.count == 1, "an empty draft is not sent")
    }

    @Test func activityFollowsTheReply() async throws {
        try await listen()
        #expect(model.activity == .listening)
        service.stream.send(.speaking)
        try await until { model.activity == .speaking }
        #expect(model.microphone.state == .open, "the microphone stays open for an interruption")
        service.stream.send(.replyPaused)
        try await until { model.activity == .replyPaused }
        service.stream.send(.replyEnded(.init(end: .interruptedByUser, failedParts: 0)))
        try await until { model.activity == .listening }
        #expect(model.notices.isEmpty)
        await model.stop()
        #expect(model.activity == .idle)
        #expect(model.microphone.state == .closed)
    }

    @Test func everyFailureIsShownAndAnotherStartWorks() async throws {
        try await listen()
        let cause = DictationError.Cause(Refusal())
        service.stream.send(.replyPartFailed(.init(text: "part", reason: .timedOut)))
        service.stream.send(.replyEnded(.init(end: .playbackFailed(cause), failedParts: 1)))
        service.stream.send(.recognitionFailed(.listening(.recognitionFailed(cause))))
        service.stream.send(.text("so far"))
        service.stream.finish(.ended(.init(error: .listening(.interrupted), releaseError: nil)))
        try await until { model.microphone.state == .closed }
        #expect(model.notices.count == 4)
        #expect(model.notices.last?.text == ConversationError.listening(.interrupted).localizedDescription)
        #expect(model.drafts.map(\.text) == ["so far"])
        try await listen()
        #expect(model.notices.isEmpty)
        await model.stop()
    }

    @Test func aReplyGivenUpWithoutASoundSaysThatTheRestWasSkipped() async throws {
        try await listen()
        let cause = DictationError.Cause(Refusal())
        for part in ["One.", "Two.", "Three."] { service.stream.send(.replyPartFailed(.init(text: part, reason: .failed(cause)))) }
        service.stream.send(.replyEnded(.init(end: .gaveUp, failedParts: 3, unheard: .noSound(nil))))
        try await until { model.notices.count == 4 }
        #expect(model.notices.last?.text == "The reply stopped: too many parts could not be spoken. Any parts after them were skipped.")
        // One part and nothing after it: its own message is enough.
        service.stream.send(.replyPartFailed(.init(text: "Four.", reason: .noAudio)))
        service.stream.send(.replyEnded(.init(end: .playbackFailed(.init(UnheardReply.noSound(nil))), failedParts: 1, unheard: .noSound(nil))))
        service.stream.send(.text("next"))
        try await until { model.liveText == "next" }
        #expect(model.notices.count == 5)
        await model.stop()
    }

    @Test func aRefusedStartAndAFailedReplyAreShown() async throws {
        service.stream.refusal = Refusal()
        model.start()
        try await until { !model.notices.isEmpty }
        #expect(model.notices.map(\.text) == ["Refused"])
        #expect(model.microphone.state == .closed)
        replies.refusal = Refusal()
        model.drafts = [Draft(text: "one")]
        await model.send(model.drafts[0].id)
        #expect(model.notices.count == 2)
        #expect(!model.isAnswering)
        #expect(model.drafts.map(\.text) == ["one"], "the words are kept")
    }
}
