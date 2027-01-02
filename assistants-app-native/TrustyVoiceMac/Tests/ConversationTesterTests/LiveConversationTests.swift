import Foundation
import Testing
import TrustyVoiceKit
@testable import ConversationTester
@testable import VoiceMacCore

/// The whole way of a conversation, with stand-ins for the microphone, the assistant and the gateway.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct LiveConversationTests {
    private let rig = LiveRig()

    // MARK: Questions and answers

    @Test func aQuestionIsAnsweredInTheMarinVoiceAndTheNextOneFollows() async {
        #expect(rig.phase == .off && rig.desk.holder == nil && rig.talks.isEmpty, "nothing opens before Start")
        await rig.begin()
        #expect(rig.desk.holder == .conversation && rig.model.state.isMicrophoneOpen)
        await rig.ask("What time is it?")
        #expect(rig.phase == .waiting)
        rig.assistant.grow("It is **noon**. And")
        await rig.wait { rig.talk.spoken == ["It is noon."] }
        rig.assistant.finish("It is **noon**. And it is sunny.")
        await rig.wait { rig.talk.spoken == ["It is noon.", "And it is sunny."] }
        rig.talk.send(.speaking)
        await rig.wait { rig.phase == .speaking }
        rig.spoken()
        await rig.wait { rig.phase == .listening }
        await rig.ask("And tomorrow?")
        rig.assistant.finish("Rain.")
        await rig.wait { rig.talk.spoken.last == "Rain." }
        rig.spoken()
        await rig.wait { rig.phase == .listening }
        #expect(rig.texts == ["What time is it?", "It is noon. And it is sunny.", "And tomorrow?", "Rain."])
        #expect(rig.marks == [nil, nil, nil, nil])
        #expect(rig.link.assistants.count == 1 && rig.link.service.calls == ["start"], "one conversation")
        #expect(rig.talk.calls == ["start", "speak", "speak"])
    }

    @Test func speakingOverTheAnswerStopsItAndSendsTheNewWords() async {
        await rig.begin()
        await rig.ask("Tell me about dogs")
        rig.assistant.grow("Dogs are old friends. They")
        await rig.wait { rig.talk.spoken.count == 1 }
        rig.talk.send(.speaking, .replyPaused, .replyEnded(ReplyOutcome(end: .interruptedByUser)), .listening)
        await rig.ask("No, about cats")
        #expect(rig.assistant.asked == ["Tell me about dogs", "No, about cats"] && rig.assistant.cancels == 1)
        #expect(rig.marks == [nil, .stopped, nil])
        rig.assistant.finish("Cats are quiet.")
        await rig.wait { rig.talk.spoken.last == "Cats are quiet." }
        #expect(rig.talk.spoken.count == 2)
    }

    /// The first words were cancelled before they left, so they are part of the next turn and are sent once.
    @Test func wordsThatHadNotLeftAreJoinedToTheNext() async {
        await rig.begin()
        await rig.ask("I would like")
        rig.assistant.losesNext = true
        await rig.ask("two eggs")
        #expect(rig.assistant.asked.last == "I would like two eggs")
        #expect(rig.texts == ["I would like two eggs"] && rig.marks == [nil])
    }

    @Test func wordsBeforeTheEndOfTheOldTurnAreOneTurn() async {
        await rig.begin()
        await rig.ask("one")
        rig.assistant.isHeld = true
        rig.say("two")
        rig.say("yes")
        rig.say("three")
        await rig.wait { rig.texts == ["one", "two three", "yes"] }
        #expect(rig.assistant.asked == ["one"], "the old turn has not ended")
        rig.assistant.isHeld = false
        await rig.wait { rig.assistant.asked.count == 2 }
        #expect(rig.assistant.asked == ["one", "two three"], "a yes is never joined")
        #expect(rig.lastMark == .notSent(reason: "Say a full sentence."))
    }

    @Test func aYesAndADeclineAreHeldAndTheAnswerGoesOn() async {
        await rig.begin()
        #expect(rig.talk.keepsReply("Yes.") && !rig.talk.keepsReply("no thanks"))
        await rig.ask("one")
        rig.say("Yes.")
        rig.say("No pa-3f9c0a12be.")
        await rig.wait { rig.texts.count == 3 }
        #expect(rig.marks.suffix(2) == [.notSent(reason: "Say a full sentence."), .notSent(reason: "Say a full sentence.")])
        rig.assistant.finish("Done.")
        await rig.wait { rig.talk.spoken == ["Done."] }
        #expect(rig.assistant.asked == ["one"] && rig.assistant.cancels == 0)
    }

    @Test func theOwnVoiceAndHalfWordsAreShownAndNotSent() async {
        await rig.begin()
        await rig.ask("one")
        rig.assistant.finish("The weather is nice.")
        await rig.wait { rig.talk.spoken.count == 1 }
        rig.talk.send(.speaking, .replyEnded(ReplyOutcome(end: .finished)),
                      .turn(VoiceTurn(text: "weather is nice", mayBeEcho: true)), .turn(VoiceTurn(text: "please", isComplete: false)))
        await rig.wait { rig.texts.count == 4 }
        #expect(rig.marks[2] == .ownVoice)
        if case .notSent? = rig.lastMark {} else { Issue.record("no mark") }
        #expect(rig.assistant.asked == ["one"])
    }

    // MARK: Failures

    @Test func withoutMarinTheAnswerIsWrittenAndThePageSaysWhy() async {
        await rig.begin()
        await rig.ask("one")
        rig.assistant.finish("First. Second.")
        await rig.wait { rig.talk.spoken.count == 2 }
        let busy = SpeechPartFailure(text: "First.", reason: .failed(.init(LinkProblem("She is busy.", turn: .sent, endsListening: false))))
        rig.talk.send(.replyPartFailed(busy))
        rig.spoken(ReplyOutcome(end: .gaveUp, failedParts: 2))
        await rig.wait { rig.phase == .listening }
        #expect(rig.texts.last == "First. Second." && rig.lastMark == .marinUnavailable(reason: "She is busy."))
        rig.talk.refuse(.anotherAppRecords)
        await rig.ask("two")
        rig.assistant.finish("Third.")
        await rig.wait { rig.phase == .listening && rig.texts.last == "Third." }
        #expect(rig.lastMark == .marinUnavailable(reason: ConversationError.anotherAppRecords.localizedDescription))
    }

    /// A short answer ends before the kit gives up, and then the kit knows only that there was no sound.
    @Test(arguments: [1, 2, 5], [
        MarinRefusal.dailyLimit(spent: 20, limit: 20, resets: Date(timeIntervalSince1970: 1_798_693_200)).localizedDescription,
        "Your Mac is busy with other spoken answers.", "Your Mac cannot be reached."
    ]) func theReasonOfTheGatewayComesBeforeThatOfTheSpeaker(parts: Int, reason: String) async {
        await rig.begin()
        await rig.ask("one")
        rig.assistant.finish((1...parts).map { "Part \($0) here." }.joined(separator: " "))
        await rig.wait { rig.talk.spoken.count == parts }
        // The kit gives up after three.
        let failed = min(parts, 3), silent = UnheardReply.noSound("Desk")
        for part in rig.talk.spoken.prefix(failed) {
            rig.talk.send(.replyPartFailed(SpeechPartFailure(text: part, reason: .failed(.init(LinkProblem(reason, turn: .sent, endsListening: false))))))
        }
        rig.spoken(ReplyOutcome(end: parts < 3 ? .playbackFailed(.init(silent)) : .gaveUp, failedParts: failed, unheard: silent))
        await rig.wait { rig.phase == .listening }
        #expect(rig.lastMark == .marinUnavailable(reason: reason))
    }

    /// The user can change these at the Mac, so they come before what the gateway said.
    @Test(arguments: [UnheardReply.muted("Desk"), .volumeZero("Desk"), .noOutput("Desk")])
    func theReasonOfTheSpeakerStays(unheard: UnheardReply) async {
        await rig.begin()
        await rig.ask("one")
        rig.assistant.finish("First.")
        await rig.wait { rig.talk.spoken.count == 1 }
        rig.talk.send(.replyPartFailed(SpeechPartFailure(text: "First.", reason: .timedOut)))
        rig.spoken(ReplyOutcome(end: .playbackFailed(.init(unheard)), failedParts: 1, unheard: unheard))
        await rig.wait { rig.phase == .listening }
        #expect(rig.lastMark == .marinUnavailable(reason: unheard.localizedDescription))
    }

    /// Words that were refused outside an interruption have their own line, and no other line takes their mark.
    @Test func aRefusedTurnIsNotJoinedAndChangesNoOtherLine() async {
        await rig.begin()
        await rig.ask("one")
        await rig.ask("two")
        rig.assistant.fail(LinkProblem("Refused.", turn: .notSent, endsListening: false))
        await rig.wait { rig.phase == .listening }
        let marks = rig.marks
        #expect(marks.last == .notSent(reason: "Refused.") && marks.first != marks.last)
        await rig.ask("three")
        #expect(rig.assistant.asked == ["one", "two", "three"] && rig.texts == ["one", "two", "three"])
        rig.assistant.fail(LinkProblem("Refused.", turn: .notSent, endsListening: false))
        await rig.wait { rig.phase == .listening }
        rig.model.act(.stop)
        await rig.wait { !rig.model.isRunning && rig.link.service.calls.last == "end id-1" }
        await rig.assistant.waitUntilIdle()
        #expect(Array(rig.marks.prefix(2)) == marks)
    }

    @Test func aMutedSpeakerIsNamed() async {
        await rig.begin()
        await rig.ask("one")
        rig.assistant.finish("First.")
        await rig.wait { rig.talk.spoken.count == 1 }
        rig.talk.send(.speaking)
        let muted = UnheardReply.muted("Desk")
        rig.spoken(ReplyOutcome(end: .playbackFailed(.init(muted)), unheard: muted))
        await rig.wait { rig.phase == .listening }
        #expect(rig.lastMark == .notSpokenToEnd && rig.model.state.notice == "Desk is muted.")
    }

    @Test func aReachedLimitStartsNothingAndGivesTheReason() async {
        let limit = MarinRefusal.dailyLimit(spent: 20, limit: 20, resets: Date(timeIntervalSince1970: 1_798_693_200))
        rig.link.service.refusal = limit
        rig.model.act(.start)
        await rig.wait { rig.phase == .error(limit.localizedDescription) }
        #expect(rig.talks.isEmpty && rig.desk.holder == nil && !rig.model.state.isMicrophoneOpen)
        rig.link.service.refusal = nil
        rig.link.refusal = .unreachable
        rig.model.act(.start)
        await rig.wait { rig.phase == .error(SpokenTurnRefusal.unreachable.localizedDescription) }
        #expect(rig.talks.isEmpty && rig.desk.holder == nil)
    }

    @Test func eachFailedTurnSaysWhatBecameOfIt() async {
        await rig.begin()
        let cases: [(LinkProblem.Turn, ConversationState.Turn.Mark)] = [
            (.notSent, .notSent(reason: "Away.")), (.notConfirmed, .notConfirmed), (.sent, .noAnswer(reason: "Away."))
        ]
        for (turn, mark) in cases {
            await rig.ask("question")
            rig.assistant.fail(LinkProblem("Away.", turn: turn, endsListening: false))
            await rig.wait { rig.phase == .listening }
            #expect(rig.lastMark == mark)
        }
        await rig.ask("last")
        rig.assistant.fail(LinkProblem("The session is over.", turn: .notSent, endsListening: true))
        await rig.wait { !rig.model.isRunning }
        #expect(rig.phase == .error("The session is over.") && rig.desk.holder == nil)
    }

    @Test func withoutEchoRemovalThePageOffersTheChoices() async {
        await rig.begin()
        rig.talk.end(ConversationOutcome(error: .voiceProcessingUnavailable(.init(CocoaError(.featureUnsupported)))))
        await rig.wait { !rig.model.isRunning }
        #expect(rig.model.state.buttons == [.tryAgain, .headphones, .noInterruption, .removePairing])
        #expect(rig.phase == .error(ConversationTexts.echoChoice) && rig.desk.holder == nil)
        await rig.begin(.startWithHeadphones)
        #expect(rig.talk.echo == .headphones && rig.model.state.canInterrupt && !rig.model.state.offersEchoChoice)
        rig.model.act(.stop)
        await rig.wait { !rig.model.isRunning }
        await rig.begin(.startWithoutInterruption)
        #expect(rig.talk.echo == .noInterruption && !rig.model.state.canInterrupt)
        rig.model.act(.stop)
        await rig.wait { !rig.model.isRunning }
        await rig.begin()
        #expect(rig.talk.echo == .systemRemoval)
    }

    // MARK: Pauses and ends

    @Test func anotherAppThatRecordsPausesTheConversation() async {
        await rig.begin()
        await rig.ask("one")
        rig.talk.send(.text("half a"), .paused(OtherRecorder(name: "Notes")), .microphone(isOpen: false))
        await rig.wait { rig.phase == .pausedByOtherApp && !rig.model.state.isMicrophoneOpen }
        #expect(rig.model.state.notice?.contains("not sent") == true && rig.model.state.heard.isEmpty)
        rig.assistant.finish("Done.")
        await rig.wait { rig.texts.last == "Done." && rig.lastMark != nil }
        #expect(rig.phase == .pausedByOtherApp && rig.talk.spoken.isEmpty)
        rig.talk.send(.microphone(isOpen: true), .listening)
        await rig.wait { rig.phase == .listening }
        #expect(rig.desk.holder == .conversation)
    }

    /// The end at the gateway comes before the lock, which would close it.
    @Test(arguments: [TesterEnd.shortcut, .fullClosed, .fullAway, .asleep, .quit])
    func everyEndGivesTheMicrophoneBack(why: TesterEnd) async {
        await rig.begin()
        await rig.ask("one")
        rig.desk.askToEnd(why)
        #expect(rig.phase == .closing)
        await rig.model.waitUntilFinished()
        #expect(rig.desk.holder == nil && !rig.model.isRunning && !rig.model.state.isMicrophoneOpen)
        await rig.wait { rig.link.service.calls == ["start", "end id-1"] }
        #expect(rig.link.calls.contains("leave after end id-1") == (why != .shortcut))
        await rig.wait { rig.assistant.cancels == 1 }
        #expect((rig.model.state.notice == nil) == (why == .quit))
        let isFree = rig.desk.take(.meeting) { _ in }
        #expect(isFree)
    }

    @Test func aStopBeforeTheMicrophoneOpensLeavesNothingOpen() async {
        rig.model.act(.start)
        rig.model.act(.stop)
        await rig.wait { !rig.model.isRunning }
        #expect(rig.desk.holder == nil && !rig.model.state.isMicrophoneOpen && rig.phase == .off)
        #expect(rig.talks.allSatisfy { $0.calls.contains("stop") })
    }

    @Test func aMicrophoneThatClosesLateIsGivenBackThen() async {
        await rig.begin()
        rig.talk.holdClose(true)
        rig.talk.end(ConversationOutcome(releaseError: .listening(.microphoneDidNotStop)))
        await rig.wait { rig.model.state.notice?.contains("still closing") == true }
        #expect(rig.desk.holder == .conversation && rig.phase == .closing)
        rig.talk.holdClose(false)
        await rig.wait { !rig.model.isRunning }
        #expect(rig.desk.holder == nil)
    }

    @Test func aUsedMicrophoneStartsNothing() {
        let isTaken = rig.desk.take(.meeting) { _ in }
        #expect(isTaken)
        rig.model.act(.start)
        #expect(!rig.model.isRunning && rig.link.calls.isEmpty && rig.model.state.notice?.contains("meeting") == true)
    }

    @Test func aLongSilenceStartsAnotherMarinConversation() async {
        rig.link.service.idleSeconds = 0
        await rig.begin()
        await rig.ask("one")
        #expect(rig.link.service.calls == ["start", "start"])
        let start = ContinuousClock.now, ticket = MarinTicket(MarinConversation(id: "a", idleSeconds: 600), at: start)
        #expect(!ticket.isIdle(at: start + .seconds(539)) && ticket.isIdle(at: start + .seconds(540)), "a minute before the gateway")
        #expect(ticket.use(at: start + .seconds(600)) == "a" && !ticket.isIdle(at: start + .seconds(601)))
    }

    // MARK: Pairing and session

    @Test func thePageGoesFromTheCodeToStartAndBack() async {
        rig.link.state = .unpaired
        #expect(rig.phase == .needsPairing && rig.model.state.buttons == [.useCode])
        rig.model.act(.useCode("sample"))
        #expect(rig.model.state.pairing == .confirm(address: "mac.example"))
        rig.model.act(.cancelPairing)
        #expect(rig.link.calls == ["dropOffer"] && rig.phase == .needsPairing)
        rig.model.act(.useCode("sample"))
        rig.model.act(.pair)
        await rig.wait { rig.phase == .off && rig.model.state.dailyLimit == 20 }
        #expect(rig.model.state.buttons == [.start, .removePairing])
        rig.link.state = .approving(characters: "AB12")
        #expect(rig.model.state.pairing == .approval(fingerprint: "AB12") && rig.phase == .needsPairing)
        rig.model.act(.cancelPairing)
        #expect(rig.phase == .locked && rig.model.state.buttons == [.unlock, .removePairing])
        rig.model.act(.start)
        #expect(!rig.model.isRunning, "without a session nothing starts")
        rig.model.act(.unlock)
        await rig.wait { rig.phase == .off }
        rig.link.state = .revoked
        #expect(rig.phase == .revoked && rig.model.state.buttons == [.removePairing])
        rig.model.act(.removePairing)
        #expect(rig.phase == .needsPairing)
    }

    @Test func aNewConversationHasItsOwnTurns() async {
        await rig.begin()
        await rig.ask("one")
        rig.model.act(.stop)
        await rig.wait { !rig.model.isRunning }
        #expect(rig.texts == ["one"], "the last conversation stays until the next Start")
        await rig.begin()
        #expect(rig.link.assistants.count == 2 && rig.texts.isEmpty)
    }

    @Test func touchIDIsKnownBeforeThePageAndLookedForAgain() {
        rig.link.state = .locked
        #expect(rig.model.state.canUseTouchID)
        rig.link.canUseTouchID = false
        rig.model.lookForTouchID()
        #expect(rig.model.state.buttons == [.removePairing] && rig.model.state.detail == ConversationTexts.noTouchID)
    }

    // MARK: Texts and level

    @Test func theSignsOfMarkdownAreNotSpoken() {
        #expect(PlainAnswer.of("## Title\n- **one** and `two`\n> [three](https://a.invalid)") == "Title\none and two\nthree")
        #expect(PlainAnswer.of("2 * 3 = 6") == "2 * 3 = 6")
    }

    @Test func theLevelHasTheStepsOfTheMeter() {
        #expect(ConversationState.level(of: []) == 0 && ConversationState.level(of: [0, 0]) == 0)
        #expect(ConversationState.level(of: [1, -1]) == 1)
        #expect(ConversationState.level(of: [0.1, -0.1]) == 0.8, "-20 dB: the fourth of five bars")
    }
}
