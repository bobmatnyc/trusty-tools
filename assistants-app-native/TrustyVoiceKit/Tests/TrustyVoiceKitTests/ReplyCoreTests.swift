import Foundation
import Testing
@testable import TrustyVoiceKit

struct ReplyCoreTests {
    let rig = ConversationRig()

    private var failures: [SpeechPartFailure] {
        rig.events.compactMap { event -> SpeechPartFailure? in
            if case .replyPartFailed(let failure) = event { failure } else { nil }
        }
    }

    @Test func partsAreRequestedAheadAndInOrder() throws {
        rig.listen()
        try rig.speak("One.", "---", "Two.")
        #expect(rig.fetched == ["One."])
        rig.audio()
        rig.partEnds()
        #expect(rig.fetched == ["One.", "Two."], "while the first one plays")
        rig.played()
        rig.audio(5)
        rig.partEnds()
        #expect(rig.replyEnds.isEmpty)
        rig.played(5)
        #expect(rig.replyEnds == [.finished])
    }

    @Test func aMinuteOfUnplayedAudioHoldsTheNextRequest() throws {
        rig.listen()
        try rig.speak("One.", "Two.")
        rig.audio(600)
        rig.partEnds()
        #expect(rig.fetched == ["One."])
        rig.played(1)
        #expect(rig.fetched == ["One.", "Two."])
    }

    @Test func aFailedPartDoesNotEndTheReply() throws {
        rig.listen()
        try rig.speak("One.", "Two.", "Three.")
        rig.audio()
        rig.partEnds()
        rig.partEnds(Refusal())
        #expect(failures == [.init(text: "Two.", reason: .failed(.init(Refusal())))])
        #expect(rig.fetched.last == "Three.")
        rig.audio()
        rig.partEnds()
        rig.played()
        rig.played()
        #expect(rig.events.contains(.replyEnded(.init(end: .finished, failedParts: 1))))
    }

    @Test func threeFailuresInARowEndTheReplyAfterItsAudio() throws {
        rig.listen()
        try rig.speak("1", "2", "3", "4", "5", "6", "7", "8")
        rig.partEnds(Refusal())
        rig.partEnds() // No audio at all.
        rig.audio()
        rig.partEnds()
        for _ in 0..<3 { rig.partEnds(Refusal()) }
        #expect(rig.fetched == ["1", "2", "3", "4", "5", "6"])
        #expect(failures.count == 5)
        #expect(failures[1].reason == .noAudio)
        #expect(rig.replyEnds.isEmpty, "the audio that has arrived still plays")
        rig.played()
        #expect(rig.replyEnds == [.gaveUp])
        #expect(rig.events.last == .listening)
    }

    @Test func twoTimeoutsEndTheReply() throws {
        rig.listen()
        try rig.speak("One.", "Two.", "Three.")
        rig.partEnds(SpeechSourceError.timedOut)
        #expect(rig.fetched.last == "Two.")
        rig.tick(at: 29.9)
        #expect(failures.count == 1)
        rig.tick(at: 30) // The source sends nothing.
        #expect(failures.map(\.reason) == [.timedOut, .timedOut])
        #expect(rig.commands.contains(.cancelFetch))
        #expect(rig.replyEnds == [.gaveUp])
        #expect(rig.fetched == ["One.", "Two."])
        #expect(!rig.core.isOver)
    }

    @Test func aSpokenPartResetsTheTimeouts() throws {
        rig.listen()
        try rig.speak("One.", "Two.", "Three.", "Four.")
        rig.partEnds(SpeechSourceError.timedOut)
        rig.audio()
        rig.partEnds()
        rig.partEnds(SpeechSourceError.timedOut)
        #expect(rig.fetched.last == "Four.")
    }

    @Test func lateAudioOfAnEndedReplyIsNotPlayed() throws {
        rig.listen()
        try rig.speak("One.")
        rig.perform { $0.stopReply(at: rig.now) }
        rig.forgetEvents()
        rig.audio()
        rig.partEnds()
        #expect(rig.events.isEmpty)
        #expect(!rig.commands.contains { if case .play = $0 { true } else { false } })
    }
}

struct SpokenTextTests {
    @Test func aGrowingReplyGivesEachSentenceOnce() {
        var text = SpokenText()
        #expect(text.take("Dr. Lee paid 3.50 euros.", isFinal: false).isEmpty)
        #expect(text.take("Dr. Lee paid 3.50 euros. J. Doe did", isFinal: false) == ["Dr. Lee paid 3.50 euros."])
        #expect(text.take("Dr. Lee paid 3.50 euros. J. Doe did not!\nOK", isFinal: true) == ["J. Doe did not!", "OK"])
        #expect(text.take("Shorter.", isFinal: true).isEmpty)
    }

    @Test func languagesWithoutSpacesAreSplitToo() {
        var text = SpokenText()
        #expect(text.take("好的。明天见！", isFinal: false) == ["好的。", "明天见！"])
    }
}

struct ReplyEchoTests {
    @Test(arguments: [("Red car!", true), ("car red", false), ("the", true), ("", false), ("ready the red", false)])
    func wordsMatchOnlyInOneRun(_ text: String, _ matches: Bool) {
        #expect(ReplyEcho.matches(text, reply: "The red car is ready.") == matches)
    }

    @Test func theRouteDelayExtendsTheEcho() {
        var echo = ReplyEcho(ended: .seconds(1))
        echo.heard(rms: 0.1, from: .milliseconds(1_400))
        #expect(!echo.isPossible(latency: .zero))
        #expect(echo.isPossible(latency: .milliseconds(100)))
    }

    @Test func wordsBeforeALoudSoundMayBeEcho() {
        var echo = ReplyEcho(ended: .zero)
        echo.heard(rms: 0.005, from: .milliseconds(500))
        echo.noteText(at: .milliseconds(600))
        #expect(echo.isPossible(latency: .zero))
        echo.heard(rms: 0.1, from: .milliseconds(900))
        #expect(echo.isPossible(latency: .zero))
    }
}
