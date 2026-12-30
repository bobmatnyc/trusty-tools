import Foundation
import Testing
@testable import TrustyVoiceKit

struct ConversationCoreTests {
    let rig = ConversationRig()

    // MARK: Turns

    @Test func aTurnEndsAfter1350MillisecondsOfSilence() {
        rig.listen()
        rig.request.say("call the garage")
        rig.move(to: 1)
        rig.hear(1) // Still speaking.
        rig.tick(at: 2.349)
        #expect(!rig.request.ended)
        rig.tick(at: 2.35)
        #expect(rig.request.ended)
        #expect(rig.turns.isEmpty)
        rig.request.say("Call the garage.", final: true)
        #expect(rig.turns == [VoiceTurn(text: "Call the garage.", mayBeEcho: false, repeatsReply: false, isComplete: true)])
    }

    @Test func theAppCanSetTheSilenceThatEndsATurn() {
        let rig = ConversationRig(turnSilence: .milliseconds(1_800))
        rig.listen()
        rig.request.say("call the garage")
        rig.tick(at: 1.799)
        #expect(!rig.request.ended)
        rig.tick(at: 1.8)
        #expect(rig.request.ended)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "call the garage")])
    }

    @Test func aTurnWaitsAtMost350MillisecondsForItsLastWords() {
        rig.listen()
        rig.request.say("hello")
        rig.tick(at: 1.35)
        rig.tick(at: 1.699)
        #expect(rig.turns.isEmpty)
        rig.tick(at: 1.7)
        #expect(rig.turns.map(\.text) == ["hello"])
    }

    @Test func manyTurnsNeedNoNewStartAndLoseNoSound() {
        rig.listen()
        rig.request.say("one")
        rig.tick(at: 1.35)
        rig.move(to: 1.5)
        rig.hear(5) // The next turn begins while the first one waits for its last words.
        rig.tick(at: 1.7)
        #expect(rig.request.heard == [5])
        rig.request.say("two")
        rig.tick(at: 3.05)
        rig.request.send(.ended)
        #expect(rig.turns.map(\.text) == ["one", "two"])
        #expect(!rig.core.isOver)
    }

    @Test func silenceWithoutWordsIsNoTurn() {
        rig.listen()
        rig.tick(at: 10)
        #expect(rig.turns.isEmpty)
        #expect(rig.events == [.listening])
    }

    // MARK: After a reply

    /// A reply that ends at 10 s.
    private func finishReply(_ text: String = "Shall I send it, yes or no?") throws {
        rig.listen()
        try rig.startReply(text)
        rig.move(to: 10)
        rig.forget()
        rig.played()
    }

    @Test func theMicrophoneOpensAsSoonAsTheReplyEnds() throws {
        try finishReply()
        #expect(rig.events == [.replyEnded(.init(end: .finished, failedParts: 0)), .listening])
        rig.move(to: 10.1)
        rig.hear(4)
        #expect(rig.request.heard == [4])
    }

    @Test func aTurnFromTheEndOfTheReplyMayBeEcho() throws {
        try finishReply()
        rig.move(to: 10.3)
        rig.hear(3)
        rig.request.say("yes")
        rig.tick(at: 11.65)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "yes", mayBeEcho: true, repeatsReply: true, isComplete: true)])
    }

    @Test func aLaterLoudTurnIsNoEcho() throws {
        try finishReply()
        rig.move(to: 10.6)
        rig.hear(3)
        rig.request.say("call Anna")
        rig.tick(at: 12)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "call Anna", mayBeEcho: false, repeatsReply: false, isComplete: true)])
    }

    @Test func onceTheEchoIsOverRecognitionStartsAfresh() throws {
        try finishReply()
        let first = rig.request
        rig.move(to: 10.1)
        rig.hear([Float](repeating: 0.005, count: 1_600)) // The faint tail of the reply.
        rig.move(to: 10.8)
        rig.hear(0)
        rig.tick(at: 11)
        #expect(first.cancelled)
        #expect(rig.request.heard == [0], "without the tail")
        rig.move(to: 11.5)
        rig.hear(3)
        rig.request.say("yes")
        rig.tick(at: 12.9)
        rig.request.send(.ended)
        #expect(rig.turns == [VoiceTurn(text: "yes", mayBeEcho: false, repeatsReply: true, isComplete: true)])
    }

    @Test func onlyTheFirstTurnAfterAReplyIsMarked() throws {
        try finishReply()
        rig.request.say("yes")
        rig.tick(at: 11.35)
        rig.request.send(.ended)
        rig.request.say("yes")
        rig.tick(at: 12.7)
        rig.request.send(.ended)
        #expect(rig.turns.map(\.mayBeEcho) == [true, false])
    }

    // MARK: Start, failures and end

    @Test func startLimitsEndTheConversation() {
        rig.tick(at: 60)
        #expect(rig.outcome == .init(error: .listening(.permissionTimedOut), releaseError: nil))

        let opening = ConversationRig()
        opening.perform { $0.authorized(at: .zero) }
        opening.tick(at: 8)
        opening.perform { $0.released(nil) }
        #expect(opening.outcome?.error == .listening(.microphoneDidNotStart))

        let silent = ConversationRig()
        silent.perform { $0.authorized(at: .zero); $0.opened(at: .zero) }
        silent.tick(at: 3)
        silent.perform { $0.released(nil) }
        #expect(silent.outcome?.error == .listening(.noAudio))
    }

    @Test func aLostDeviceKeepsTheWordsAndNamesTheCause() {
        rig.listen()
        rig.request.say("call the")
        rig.perform { $0.heard(.failed(DictationError.audioDeviceDisconnected), at: rig.now) }
        #expect(rig.core.isOver)
        #expect(rig.request.cancelled)
        rig.perform { $0.released(nil) }
        #expect(rig.turns.map(\.isComplete) == [false])
        #expect(rig.outcome == .init(error: .listening(.audioDeviceDisconnected), releaseError: nil))
    }

    @Test func aReleaseFailureIsReported() {
        rig.listen()
        rig.perform { $0.stop(at: rig.now); $0.released(DictationError.microphoneDidNotStop) }
        #expect(rig.outcome == .init(error: nil, releaseError: .listening(.microphoneDidNotStop)))
    }

    @Test func aMicrophoneThatDoesNotCloseHoldsNobodyUp() {
        rig.listen()
        rig.perform { $0.stop(at: rig.now) }
        rig.tick(at: 2)
        #expect(rig.outcome?.releaseError == .listening(.microphoneDidNotStop))
    }

    @Test func anEndBeforeTheStartWaitsForTheEarlierAudio() {
        func stopped() -> ConversationCore {
            let core = ConversationCore(now: .zero, sampleRate: 10, recognizer: FakeRecognizer(), earlierAudioIsOpen: true,
                                        latency: { VoiceLatency() }) { _, _ in }
            core.stop(at: .zero)
            return core
        }
        let closes = stopped()
        #expect(closes.takeEvents().isEmpty)
        closes.earlierAudioClosed()
        #expect(closes.takeEvents() == [.ended(.init(error: nil, releaseError: nil))])

        let hangs = stopped()
        hangs.tick(at: .milliseconds(1_999))
        #expect(hangs.takeEvents().isEmpty)
        hangs.tick(at: .seconds(2))
        #expect(hangs.takeEvents() == [.ended(.init(error: nil, releaseError: .listening(.microphoneDidNotStop)))])
    }

    @Test func aRecognizerErrorReachesTheCaller() {
        rig.listen()
        rig.request.send(.failed(Refusal()))
        rig.perform { $0.released(nil) }
        #expect(rig.outcome?.error == .listening(.recognitionFailed(.init(Refusal()))))
    }

    @Test func aFailureOfTheLastWordsIsReportedAndTheTurnIsNotComplete() {
        rig.listen()
        rig.request.say("call the")
        rig.tick(at: 1.35)
        rig.forget()
        rig.request.send(.failed(Refusal()))
        #expect(rig.events == [
            .recognitionFailed(.listening(.recognitionFailed(.init(Refusal())))),
            .turn(VoiceTurn(text: "call the", mayBeEcho: false, repeatsReply: false, isComplete: false))
        ])
        #expect(!rig.core.isOver)
    }

    @Test func stopEndsEveryState() throws {
        let states: [(String, (ConversationRig) throws -> Void)] = [
            ("authorizing", { _ in }),
            ("opening", { rig in rig.perform { $0.authorized(at: .zero) } }),
            ("awaiting audio", { rig in rig.perform { $0.authorized(at: .zero); $0.opened(at: .zero) } }),
            ("listening", { $0.listen() }),
            ("finishing", { $0.listen(); $0.request.say("a"); $0.tick(at: 1.35) }),
            ("preparing a reply", { $0.listen(); try $0.speak("One.") }),
            ("speaking", { $0.listen(); try $0.startReply("One.") }),
            ("holding a reply back", { $0.listen(); $0.request.say("a"); try $0.startReply("One.") }),
            ("probing", { $0.listen(); try $0.startReply("One."); $0.hear(2); $0.hear(2) })
        ]
        for (name, reach) in states {
            let rig = ConversationRig()
            try reach(rig)
            let speaks = rig.core.reply != nil
            rig.forget()
            rig.perform { $0.stop(at: rig.now); $0.released(nil) }
            #expect(rig.outcome == .init(error: nil, releaseError: nil), "\(name)")
            #expect(rig.commands == (speaks ? [.cancelFetch, .stopPlayer] : []), "\(name)")
            #expect(rig.replyEnds == (speaks ? [.conversationEnded] : []), "\(name)")
            #expect(rig.recognizer.requests.allSatisfy { $0.cancelled }, "\(name)")
        }
    }
}
