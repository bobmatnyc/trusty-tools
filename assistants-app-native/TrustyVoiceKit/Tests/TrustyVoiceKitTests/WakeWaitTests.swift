import Foundation
import Testing
@testable import TrustyVoiceKit

/// The wait for the wake phrase, without threads or audio.
struct WakeWaitTests {
    let rig = ConversationRig(phrase: .heyTrusty)

    private var texts: [String] { rig.events.compactMap { if case .text(let text) = $0 { text } else { nil } } }

    /// Ticks four times a second with a voice at each tick.
    private func talk(from start: Double, to end: Double) {
        for step in 0...Int(((end - start) * 4).rounded()) {
            rig.move(to: start + Double(step) / 4)
            rig.hear(1)
            rig.tick(at: start + Double(step) / 4)
        }
    }

    // MARK: The phrase

    @Test func withoutThePhraseNothingLeavesTheCore() {
        rig.listen()
        rig.request.say("a secret")
        rig.request.say("a secret about hey Trusty", final: true)
        rig.request.say("another secret")
        rig.tick(at: 5)
        #expect(rig.events == [.waiting])
        rig.perform { $0.stop(at: rig.now) }
        rig.perform { $0.released(nil) }
        #expect(rig.events == [.waiting, .ended(.init())])
    }

    @Test func wordsInTheSameBreathAreTheFirstTurnOnce() {
        rig.listen()
        let request = rig.request
        request.say("Hey")
        request.say("Hey Trusty")
        #expect(rig.events == [.waiting, .listening])
        rig.move(to: 0.5)
        rig.hear(3)
        request.say("Hey Trusty what is on")
        request.say("Hey Trusty what is on my calendar")
        #expect(!request.cancelled, "the same request goes on")
        #expect(request.heard == [1, 3])
        rig.tick(at: 1.85)
        #expect(request.ended)
        request.say("Hey Trusty, what is on my calendar?", final: true)
        #expect(texts == ["what is on", "what is on my calendar", "what is on my calendar?"])
        #expect(rig.turns == [VoiceTurn(text: "what is on my calendar?")])
        rig.request.say("thanks")
        rig.tick(at: 3.2)
        rig.request.send(.ended)
        #expect(rig.turns.map(\.text) == ["what is on my calendar?", "thanks"], "later turns need no phrase")
    }

    @Test func aResultThatBringsAllAtOnceLosesNothing() {
        rig.listen()
        rig.request.say("Hey Trusty, call Anna", final: true)
        #expect(rig.events == [.waiting, .listening, .text("call Anna")])
    }

    @Test func thePhraseAloneIsNoTurn() {
        rig.listen()
        rig.request.say("Hey Trusty")
        rig.tick(at: 10)
        #expect(!rig.request.ended)
        #expect(rig.turns.isEmpty)
        rig.request.say("Hey Trusty call Anna")
        rig.tick(at: 11.35)
        rig.request.say("Hey Trusty call Anna", final: true)
        #expect(rig.turns == [VoiceTurn(text: "call Anna")])
    }

    /// The recognizer can start its text again after a pause.
    @Test func wordsAfterAPauseAreKeptWhenTheTextStartsAgain() {
        rig.listen()
        rig.request.say("Hey Trusty")
        rig.move(to: 1)
        rig.request.say("call Anna")
        #expect(texts == ["call Anna"])
    }

    @Test func aPauseInsideThePhraseIsAllowed() {
        rig.listen()
        let request = rig.request
        request.say("Hey")
        rig.tick(at: 1.2)
        #expect(!request.cancelled)
        request.say("Trusty")
        #expect(rig.events == [.waiting, .listening])
    }

    @Test func aPhraseInsideASentenceIsNoTriggerAndOneAfterAPauseIs() {
        rig.listen()
        let first = rig.request
        first.say("we said")
        first.say("we said hey Trusty")
        #expect(rig.events == [.waiting])
        rig.tick(at: 0.7)
        #expect(first.cancelled)
        rig.request.say("Hey Trusty")
        #expect(rig.events == [.waiting, .listening])
    }

    // MARK: A result that changes

    @Test func aCorrectedPhraseGoesBackToWaitingAndSendsNothing() {
        rig.listen()
        rig.request.say("Hey trusty")
        rig.request.say("Hey trust me I know")
        #expect(rig.events == [.waiting, .listening, .waiting])
        rig.request.say("Hey Trusty")
        #expect(rig.events.count == 3, "the rest of that sentence is no start")
        rig.tick(at: 0.7)
        rig.request.say("Hey Trusty")
        #expect(rig.events.last == .listening)
    }

    @Test func aLastResultWithoutThePhraseIsNotDelivered() {
        rig.listen()
        let request = rig.request
        request.say("Hey trustee board")
        rig.tick(at: 1.35)
        #expect(request.ended)
        rig.move(to: 1.5)
        rig.hear(4)
        request.say("The trustee board", final: true)
        #expect(rig.turns.isEmpty)
        #expect(rig.events.last == .waiting)
        #expect(rig.request.heard == [4], "the sound since then is not lost")
        #expect(rig.recognizer.requests.count == 2)
    }

    /// The tapped card's answer comes after a false start, which is then corrected.
    @Test(arguments: [false, true])
    func aCorrectedPhraseEndsAReplyThatHasNotPlayed(hasAudio: Bool) throws {
        rig.listen()
        rig.request.say("Hey Trusty")
        try rig.speak("The answer.")
        if hasAudio { rig.audio() }
        rig.forget()
        rig.request.say("Hey trust me I know")
        let expected: [ConversationEvent] = [.replyEnded(.init(end: .stopped)), .waiting]
        #expect(rig.events == expected)
        #expect(rig.commands == [.cancelFetch, .stopPlayer])
        rig.audio()
        rig.partEnds()
        for second in 1...10 {
            rig.tick(at: Double(second))
            rig.request.say("a secret")
        }
        #expect(rig.events == expected, "no .speaking, no text and no turn")
        #expect(rig.commands == [.cancelFetch, .stopPlayer], "nothing plays")
        rig.tick(at: 12)
        rig.request.say("Hey Trusty")
        #expect(rig.events == expected + [.listening])
    }

    enum LastResult: CaseIterable { case late, none, failed }

    @Test(arguments: LastResult.allCases)
    func aFirstTurnWithoutAFinalResultIsNotComplete(_ last: LastResult) {
        rig.listen()
        let request = rig.request
        request.say("Hey trustee board")
        rig.tick(at: 1.35)
        switch last {
        case .late:
            rig.tick(at: 1.7)
            request.say("The trustee board", final: true)
        case .none: request.send(.ended)
        case .failed: request.send(.failed(Refusal()))
        }
        #expect(rig.turns == [VoiceTurn(text: "board", isComplete: false)])
        rig.request.say("thanks")
        rig.tick(at: 3.05)
        rig.request.send(.ended)
        #expect(rig.turns.last == VoiceTurn(text: "thanks"), "only the first turn needs it")
    }

    @Test func aFinalResultWithThePhraseCountsForTheWholeFirstTurn() {
        rig.listen()
        rig.request.say("Hey Trusty", final: true)
        rig.request.say("call Anna")
        rig.tick(at: 1.35)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "call Anna")])
    }

    @Test func withoutAWaitAFirstTurnNeedsNoFinalResult() {
        let rig = ConversationRig()
        rig.listen()
        rig.request.say("Hey Trusty board")
        rig.tick(at: 1.35)
        rig.tick(at: 1.7)
        #expect(rig.turns == [VoiceTurn(text: "Hey Trusty board")])
    }

    // MARK: A long wait

    @Test func aQuietWaitTakesANewRequestEachFiftySeconds() {
        rig.listen()
        for second in 1...3_600 { rig.tick(at: Double(second)) }
        #expect((70...72).contains(rig.recognizer.requests.count))
        let running = rig.recognizer.requests.filter { !$0.cancelled }
        #expect(running.count == 1)
        rig.request.say("Hey Trusty")
        #expect(rig.events == [.waiting, .listening])
    }

    @Test func talkWithoutAPauseKeepsLessThanAMinute() {
        rig.listen()
        for second in 1...300 {
            rig.move(to: Double(second))
            rig.hear(1)
            rig.request.say("word \(second)")
            rig.tick(at: Double(second))
            #expect(rig.core.recent.count <= 1)
            #expect(rig.core.transcript.words.count < 1_000)
        }
        #expect(rig.events == [.waiting])
    }

    @Test func aRolloverInsideASentenceNeedsAPauseFirst() {
        rig.listen()
        var number = 0
        for second in 1...58 {
            talk(from: Double(second), to: Double(second) + 0.75)
            number += 1
            rig.recognizer.requests[0].say("a long story \(number)")
        }
        #expect(rig.recognizer.requests.count == 2)
        rig.request.say("Hey Trusty")
        #expect(rig.events == [.waiting], "it may be the middle of the sentence")
        rig.tick(at: 60.5)
        #expect(rig.recognizer.requests.count == 3)
        rig.request.say("Hey Trusty")
        #expect(rig.events == [.waiting, .listening])
    }

    @Test func aRequestThatTheRecognizerEndsIsReplaced() {
        rig.listen()
        rig.request.send(.ended)
        #expect(rig.recognizer.requests.count == 2)
        #expect(rig.request.heard == [1], "nothing was recognised in it, so its sound is given again")
        rig.request.say("Hey Trusty")
        #expect(rig.events == [.waiting, .listening])
    }

    @Test func steadyNoiseDoesNotKeepAnOldSentence() {
        rig.listen()
        rig.request.say("we said")
        talk(from: 0.25, to: 1.25)
        #expect(rig.recognizer.requests.count == 1)
        talk(from: 1.5, to: 1.5)
        #expect(rig.recognizer.requests.count == 2)
        #expect(!rig.request.heard.isEmpty, "the newest sound is given again")
        rig.request.say("Hey Trusty")
        #expect(rig.events.last == .listening)
    }

    // MARK: Replies and the end

    /// A reply plays only after a phrase that stands. What the user says after it is held once, because no final
    /// result held the phrase.
    @Test func theVoiceOfTheAssistantCannotStartAConversation() throws {
        rig.listen()
        #expect(throws: ConversationError.notRunning) { try rig.speak("Hey Trusty.") }
        rig.request.say("Hey Trusty")
        try rig.startReply("Hey Trusty.")
        rig.request.say("Hey trust me")
        rig.tick(at: 0.7)
        rig.tick(at: 3)
        #expect(!rig.events.contains(.speaking), "the phrase was taken back before the answer played")
        rig.request.say("Hey Trusty")
        rig.forget()
        rig.move(to: 7)
        try rig.startReply("Say hey Trusty to start.")
        let count = rig.recognizer.requests.count
        #expect(rig.events == [.speaking])
        rig.move(to: 8)
        rig.hear(1)
        #expect(rig.recognizer.requests.count == count, "nothing is recognised while the reply plays")
        rig.played()
        rig.request.say("Hey Trusty")
        #expect(!rig.events.contains(.waiting))
        rig.tick(at: 9.35)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "Hey Trusty", mayBeEcho: true, repeatsReply: true, isComplete: false)])
    }

    @Test(arguments: [DictationError.interrupted, .audioDeviceDisconnected])
    func aLostMicrophoneEndsTheWaitWithItsCause(_ error: DictationError) {
        rig.listen()
        rig.request.say("a secret")
        rig.perform { $0.heard(.failed(error), at: rig.now) }
        #expect(rig.core.isOver)
        rig.perform { $0.released(nil) }
        #expect(rig.events == [.waiting, .ended(.init(error: .listening(error)))])
    }

    @Test func aStopAfterThePhraseKeepsTheWordsWithoutIt() {
        rig.listen()
        rig.request.say("Hey Trusty call")
        rig.perform { $0.stop(at: rig.now) }
        #expect(rig.turns == [VoiceTurn(text: "call", isComplete: false)])
    }
}

/// The same through the public calls.
@Suite(.timeLimit(.minutes(1)))
struct WakeConversationTests {
    let recognizer = FakeRecognizer()
    let audio = FakeVoiceAudio()
    let clock = ManualClock()

    private func make(servers: Bool = false) -> VoiceConversation {
        VoiceConversation(recognizer: recognizer, speech: FakeSpeech(), audio: audio, clock: clock,
                          allowsServerRecognition: servers)
    }

    @Test func theWaitAndTheFirstTurnReachTheCaller() async throws {
        let conversation = make()
        var events = try await conversation.start(waitingFor: .heyTrusty).makeAsyncIterator()
        #expect(await events.next() == .microphone(isOpen: true))
        #expect(await events.next() == .waiting)
        recognizer.lastRequest.say("Hey Trusty call Anna")
        #expect(await events.next() == .listening)
        #expect(await events.next() == .text("call Anna"))
        await conversation.stop()
        #expect(await events.next() == .turn(VoiceTurn(text: "call Anna", isComplete: false)))
        var next = try await conversation.start().makeAsyncIterator()
        _ = await next.next()
        #expect(await next.next() == .listening, "a later start does not wait by itself")
        await conversation.stop()
    }

    @Test func anAnswerForAPhraseTakenBackIsNeverPlayed() async throws {
        let conversation = make()
        var events = try await conversation.start(waitingFor: .heyTrusty).makeAsyncIterator()
        while let event = await events.next(), event != .waiting {}
        await #expect(throws: ConversationError.notRunning) { try await conversation.speak("The answer.") }
        recognizer.lastRequest.say("Hey Trusty")
        #expect(await events.next() == .listening)
        try await conversation.speak("The answer.")
        recognizer.lastRequest.say("Hey trust me I know")
        #expect(await events.next() == .replyEnded(.init(end: .stopped)))
        #expect(await events.next() == .waiting)
        clock.advance(by: .seconds(5))
        recognizer.lastRequest.say("a secret")
        await conversation.stop()
        #expect(await events.next() == .microphone(isOpen: false))
        #expect(await events.next() == .ended(.init()))
        #expect(audio.played.isEmpty)
    }

    @Test func aWaitNeverUsesServers() async throws {
        recognizer.supportsOnDevice = false
        let conversation = make(servers: true)
        #expect(!recognizer.isOnDeviceOnly)
        var events = try await conversation.start(waitingFor: .heyTrusty).makeAsyncIterator()
        #expect(await events.next() == .ended(.init(error: .listening(.onDeviceRecognitionUnavailable))))
        #expect(recognizer.isOnDeviceOnly)
        #expect(audio.starts == 0)
    }
}
