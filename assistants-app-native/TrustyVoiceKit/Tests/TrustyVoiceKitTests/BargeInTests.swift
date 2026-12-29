import Foundation
import Testing
@testable import TrustyVoiceKit

/// Every reply here says "The red car is ready." and plays from the time 0.
struct BargeInTests {
    let rig = ConversationRig()

    private func speaking() throws {
        rig.listen()
        try rig.startReply("The red car is ready.")
        rig.forget()
    }
    /// A voice pauses the reply at 0.2 s and goes on after 0.52 s, when the reply has left the room.
    private func probing() throws {
        try speaking()
        rig.move(to: 0.1)
        rig.hear(2)
        rig.move(to: 0.2)
        rig.hear(2)
        rig.move(to: 0.7)
        rig.hear(3)
        rig.move(to: 0.8)
        rig.hear(3)
    }

    @Test func nothingIsRecognisedWhileTheReplyPlays() throws {
        try speaking()
        let requests = rig.recognizer.requests
        #expect(requests.allSatisfy { $0.cancelled })
        rig.hear(1)
        requests.last?.say("the red car")
        #expect(rig.events.isEmpty)
        #expect(rig.recognizer.requests.count == requests.count)
    }

    @Test func onlySustainedVoicePausesTheReply() throws {
        try speaking()
        rig.hear(2)
        rig.hear(1) // Quiet: the count starts again.
        rig.hear(2)
        #expect(rig.commands.isEmpty)
        rig.hear(Array(repeating: 0.02, count: 320)) // 0.02 s more make 0.12 s.
        #expect(rig.commands == [.pausePlayer])
        #expect(rig.events == [.replyPaused])
    }

    @Test func aShortStopSpokenOverTheReplyIsHeardAndMarked() throws {
        try speaking()
        rig.hear(0) // Before the voice.
        rig.move(to: 0.4)
        rig.hear(2)
        rig.move(to: 0.5)
        rig.hear(3) // The reply pauses here.
        rig.move(to: 0.6)
        rig.hear(4)
        #expect(rig.request.heard == [2, 3, 4])
        rig.request.say("stop")
        #expect(rig.replyEnds == [.interruptedByUser])
        rig.tick(at: 2)
        rig.request.send(.ended)
        // Nothing proves that it was the user, so the app must not take it for granted.
        #expect(rig.turns == [VoiceTurn(text: "stop", mayBeEcho: true, repeatsReply: false, isComplete: true)])
    }

    @Test func aLateEchoIsMarkedAlsoWhenTheUserSpeaksLater() throws {
        try speaking()
        rig.hear(2)
        rig.hear(2)
        rig.request.say("bread car") // A misheard echo.
        for time in [1.0, 1.1, 1.2] {
            rig.move(to: time)
            rig.hear(5)
        }
        rig.request.say("bread car yes")
        rig.tick(at: 2.6)
        rig.request.send(.ended)
        #expect(rig.turns.map(\.mayBeEcho) == [true])
    }

    /// The reply pauses at 0, words come at 0.1 s, and loud sound goes on until 0.6 s.
    private func soundGoesOn(after words: String) throws {
        try speaking()
        rig.hear(2)
        rig.hear(2)
        rig.move(to: 0.1)
        rig.hear(2)
        rig.request.say(words)
        for tenth in 2...6 {
            rig.move(to: Double(tenth) / 10)
            rig.hear(2)
        }
    }

    @Test func noiseAfterAMisheardEchoDoesNotClearTheMark() throws {
        try soundGoesOn(after: "bread car")
        rig.request.say("Bread cart") // A new spelling is not a new word.
        rig.tick(at: 2)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "Bread cart", mayBeEcho: true, repeatsReply: false, isComplete: true)])
    }

    @Test func aNewSpellingOfRejectedWordsKeepsTheMark() throws {
        try soundGoesOn(after: "red car") // The reply's own words: rejected.
        #expect(rig.replyEnds.isEmpty)
        rig.request.say("bread car")
        rig.tick(at: 2)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "bread car", mayBeEcho: true, repeatsReply: false, isComplete: true)])
    }

    // MARK: The reply's last audio is reported as played just after the pause

    /// Loud sound goes on until 0.6 s.
    private func replyEndsInTheProbe(after words: String?) throws {
        try speaking()
        rig.hear(2)
        rig.hear(3)
        if let words { rig.request.say(words) }
        rig.played()
        #expect(rig.replyEnds == [.finished])
        for tenth in 1...6 {
            rig.move(to: Double(tenth) / 10)
            rig.hear(4)
        }
    }

    @Test func theFirstWordsSurviveTheEndOfThePausedReply() throws {
        try replyEndsInTheProbe(after: nil)
        #expect(rig.request.heard == [2, 3, 4, 4, 4, 4, 4, 4])
        #expect(!rig.request.cancelled)
        rig.request.say("stop please")
        rig.tick(at: 2)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "stop please", mayBeEcho: false, repeatsReply: false, isComplete: true)])
    }

    @Test func anEchoStaysMarkedAfterTheEndOfThePausedReply() throws {
        try replyEndsInTheProbe(after: "red car")
        rig.request.say("bread car")
        rig.tick(at: 2)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "bread car", mayBeEcho: true, repeatsReply: false, isComplete: true)])
    }

    @Test func rejectedWordsAreHandedOutWhenThePausedReplyHasEnded() throws {
        try replyEndsInTheProbe(after: "red car")
        rig.tick(at: 2)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "red car", mayBeEcho: true, repeatsReply: true, isComplete: true)])
    }

    @Test func aTurnThatKeepsGrowingIsTheUsers() throws {
        try soundGoesOn(after: "stop")
        rig.request.say("stop read me the list")
        rig.tick(at: 2)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "stop read me the list", mayBeEcho: false, repeatsReply: false, isComplete: true)])
    }

    @Test(arguments: [(0.6, true), (0.7, false)])
    func theDelaysOfTheRouteCountAsEcho(_ last: Double, _ mayBeEcho: Bool) throws {
        // The reply can arrive until 0.2 + 2 * 0.02 + 0.18 + 0.1 = 0.52 s after the pause.
        rig.latency = VoiceLatency(input: .milliseconds(100), output: .milliseconds(200), buffer: .milliseconds(20))
        try speaking()
        rig.hear(2)
        rig.hear(2)
        for time in stride(from: last - 0.4, through: last + 0.05, by: 0.1) {
            rig.move(to: time)
            rig.hear(3)
        }
        rig.move(to: last + 0.02)
        rig.hear(Array(repeating: 0.05, count: 320))
        rig.request.say("yes please")
        rig.tick(at: 3)
        rig.request.send(.ended)
        #expect(rig.turns.map(\.mayBeEcho) == [mayBeEcho])
    }

    @Test func wordsOfTheReplyAreRejectedAndItGoesOn() throws {
        try probing()
        rig.request.say("red car")
        rig.tick(at: 1.499)
        #expect(rig.events == [.replyPaused])
        rig.tick(at: 1.5)
        #expect(rig.events == [.replyPaused, .replyResumed])
        #expect(rig.commands == [.pausePlayer, .resumePlayer])
        #expect(rig.request.cancelled)
        rig.played()
        #expect(rig.replyEnds == [.finished])
        #expect(rig.turns.isEmpty)
    }

    @Test func otherWordsEndTheReplyAndBecomeTheTurn() throws {
        try probing()
        rig.request.say("red") // May still become other words.
        rig.request.say("read me")
        #expect(rig.commands == [.pausePlayer, .cancelFetch, .stopPlayer])
        #expect(rig.events == [.replyPaused, .replyEnded(.init(end: .interruptedByUser, failedParts: 0)),
                               .listening, .text("read me")])
        #expect(!rig.request.cancelled)
        rig.request.say("read me the list")
        rig.tick(at: 2.15)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "read me the list", mayBeEcho: false, repeatsReply: false, isComplete: true)])
    }

    @Test func aFailedProbeIsReportedAndTheReplyGoesOn() throws {
        try probing()
        rig.request.send(.failed(Refusal()))
        #expect(rig.events == [.replyPaused, .recognitionFailed(.listening(.recognitionFailed(.init(Refusal())))),
                               .replyResumed])
    }

    @Test func aProbeWithoutWordsEndsWithItsRequest() throws {
        try probing()
        rig.request.send(.ended)
        #expect(rig.events.last == .replyResumed)
    }

    @Test func aSilentMicrophoneDoesNotHoldThePausedReply() throws {
        try speaking()
        rig.hear(2)
        rig.hear(2)
        rig.tick(at: 0.699)
        #expect(rig.commands == [.pausePlayer])
        rig.tick(at: 0.7)
        #expect(rig.commands == [.pausePlayer, .resumePlayer])
    }

    @Test func endlessNoiseHoldsTheReplyForTwoSecondsAtMost() throws {
        try speaking()
        rig.hear(2)
        rig.hear(2)
        for tenth in 1...19 {
            rig.move(to: Double(tenth) / 10)
            rig.hear(2)
            rig.tick(at: Double(tenth) / 10)
        }
        #expect(rig.commands == [.pausePlayer])
        rig.tick(at: 2)
        #expect(rig.commands == [.pausePlayer, .resumePlayer])
    }

    /// The echo of the first reply would settle here, and restart recognition without the user's first words.
    @Test func aSecondReplyForgetsTheEchoOfTheFirst() throws {
        rig.listen()
        try rig.startReply("Read me.")
        rig.played()
        rig.move(to: 2)
        try speaking2()
        rig.played() // The reply ends just after its pause.
        rig.tick(at: 2.1)
        #expect(!rig.request.cancelled)
        #expect(rig.request.heard == [2, 2])
    }

    private func speaking2() throws {
        try rig.startReply("The red car is ready.")
        rig.hear(2)
        rig.hear(2)
    }

    @Test func aLostPlayerEndsTheReplyAndListens() throws {
        try speaking()
        rig.played(wasHeard: false)
        #expect(rig.replyEnds == [.playbackFailed(.init(PlaybackError.audioLost))])
        #expect(rig.events.last == .listening)
    }

    @Test func anInterruptionDuringTheReplyStopsThePlayer() throws {
        try speaking()
        rig.perform { $0.heard(.failed(DictationError.interrupted), at: rig.now) }
        #expect(rig.commands == [.cancelFetch, .stopPlayer])
        #expect(rig.replyEnds == [.conversationEnded])
        #expect(rig.core.isOver)
    }

    // MARK: The user speaks when a reply starts

    @Test func aCompleteTurnReplacesTheReplyThatWaitedForIt() throws {
        rig.listen()
        try rig.speak("One.")
        rig.hear(2)
        rig.request.say("and also")
        rig.forget()
        rig.audio()
        rig.partEnds()
        rig.move(to: 1)
        rig.hear(3)
        rig.request.say("and also milk")
        rig.tick(at: 2.34)
        #expect(rig.commands.isEmpty)
        rig.tick(at: 2.35)
        rig.request.send(.ended)
        rig.tick(at: 2.4)
        #expect(rig.replyEnds == [.replaced])
        #expect(!rig.events.contains(.speaking))
        #expect(rig.events.last == .turn(VoiceTurn(text: "and also milk")), "the caller knows the end before it gets the turn")
        #expect(rig.commands == [.cancelFetch, .stopPlayer])
        try rig.startReply("Two.")
        #expect(rig.events.last == .speaking, "the next reply is free")
    }

    /// The app does not answer these words, so nothing else would be spoken.
    @Test(arguments: [false, true]) func aTurnThatTheAppNamesLeavesTheReply(audioIsLate: Bool) throws {
        let rig = ConversationRig(keepsReply: { $0 == "yes" })
        rig.listen()
        try rig.speak("One.")
        rig.hear(2)
        rig.request.say("yes")
        if !audioIsLate { rig.audio() }
        rig.move(to: 1)
        rig.hear(3)
        rig.tick(at: 2.35)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "yes")])
        #expect(!rig.events.contains(.speaking), "the turn comes first")
        rig.tick(at: 2.4)
        if audioIsLate { rig.audio() }
        #expect(rig.replyEnds.isEmpty)
        #expect(rig.events.last == .speaking)
        rig.partEnds()
        rig.played()
        #expect(rig.replyEnds == [.finished])
        #expect(rig.turns.count == 1)
    }

    /// A turn that is not complete goes nowhere without a tap, so the reply still counts.
    @Test func aReplyOutlivesATurnThatIsNotComplete() throws {
        rig.listen()
        try rig.speak("One.")
        rig.request.say("milk")
        rig.audio() // The reply waits from 0 s on.
        rig.partEnds()
        rig.move(to: 1)
        rig.hear(3)
        rig.tick(at: 2.35)
        rig.move(to: 2.6)
        rig.hear(4) // The user goes on during the wait for the last words.
        rig.request.send(.failed(Refusal()))
        rig.tick(at: 2.7)
        #expect(rig.turns == [VoiceTurn(text: "milk", isComplete: false)])
        #expect(!rig.events.contains(.speaking))
        #expect(rig.request.heard == [4])
        #expect(rig.replyEnds.isEmpty)
        rig.tick(at: 4.6)
        #expect(rig.events.last == .speaking)
    }

    @Test func aVoiceWithoutWordsHoldsAReplyForTwoSecondsAtMost() throws {
        rig.listen()
        try rig.speak("One.")
        rig.hear(2)
        rig.audio()
        #expect(!rig.events.contains(.speaking))
        for tenth in 1...19 {
            rig.move(to: Double(tenth) / 10)
            rig.hear(2)
            rig.tick(at: Double(tenth) / 10)
        }
        #expect(!rig.events.contains(.speaking))
        rig.tick(at: 2)
        #expect(rig.events.last == .speaking)
    }

    @Test func wordsInSteadyNoiseReachTheCallerBeforeTheReplyPlays() throws {
        rig.listen()
        try rig.speak("One.")
        rig.request.say("and also")
        rig.audio()
        rig.forgetEvents()
        for tenth in 1...29 {
            rig.move(to: Double(tenth) / 10)
            rig.hear(2)
            rig.tick(at: Double(tenth) / 10)
        }
        #expect(rig.events.isEmpty)
        rig.tick(at: 3)
        #expect(rig.events == [.turn(VoiceTurn(text: "and also", mayBeEcho: false, repeatsReply: false, isComplete: false)),
                               .speaking])
    }
}
