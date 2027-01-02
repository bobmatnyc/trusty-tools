import Foundation
import Testing
@testable import TrustyVoiceKit

struct VoiceOutputTests {
    let rig = ConversationRig()
    private static let name = "Desk Speaker"

    private var outcomes: [ReplyOutcome] {
        rig.events.compactMap { if case .replyEnded(let outcome) = $0 { outcome } else { nil } }
    }
    private func isUnheard(_ reason: UnheardReply, failedParts: Int = 0) -> Bool {
        outcomes == [ReplyOutcome(end: .playbackFailed(.init(reason)), failedParts: failedParts, unheard: reason)]
    }
    private var hasPlayed: Bool { rig.commands.contains { if case .play = $0 { true } else { false } } }

    static let silent: [(VoiceOutput, UnheardReply)] = [
        (VoiceOutput(name: name, isPresent: true, isMuted: true, volume: 0.8), .muted(name)),
        (VoiceOutput(name: name, isPresent: true, isMuted: false, volume: 0), .volumeZero(name)),
        (VoiceOutput(name: name, isPresent: false), .noOutput(name)),
        (VoiceOutput(isPresent: false), .noOutput(nil))
    ]

    @Test(arguments: VoiceOutputTests.silent) func aSilentOutputStopsTheReplyBeforeItsFirstSound(output: VoiceOutput, reason: UnheardReply) throws {
        rig.output = output
        rig.listen()
        try rig.startReply("One.")
        #expect(isUnheard(reason) && !hasPlayed && !rig.events.contains(.speaking))
        // The conversation goes on, and the same text can be spoken once the output is on.
        rig.output = VoiceOutput(name: Self.name, isPresent: true, isMuted: false, volume: 0.5)
        rig.forget()
        try rig.startReply("One.")
        rig.played()
        #expect(outcomes == [ReplyOutcome(end: .finished)] && rig.turns.isEmpty)
    }

    @Test(arguments: VoiceOutputTests.silent) func aChangeDuringTheReplyEndsIt(output: VoiceOutput, reason: UnheardReply) throws {
        rig.output = VoiceOutput(name: Self.name, isPresent: true, isMuted: false, volume: 0.8)
        rig.listen()
        try rig.startReply("One.")
        rig.tick(at: 0.1)
        #expect(outcomes.isEmpty)
        rig.output = output
        rig.tick(at: 0.2)
        // Without any output the system names none; the reply still knows its speaker.
        let named = reason == .noOutput(nil) ? .noOutput(Self.name) : reason
        #expect(isUnheard(named) && rig.commands.last == .stopPlayer && rig.events.last == .listening)
    }

    /// No tick comes between the change and the last report of the player.
    @Test func aReplyThatEndsOnAMutedOutputIsNotFinished() throws {
        rig.listen()
        try rig.startReply("One.")
        rig.output = VoiceOutput(name: Self.name, isMuted: true)
        rig.played()
        #expect(isUnheard(.muted(Self.name)))
    }

    @Test(arguments: [VoiceOutput(), VoiceOutput(name: "Desk Speaker", isPresent: true), VoiceOutput(name: "Desk Speaker", isPresent: true, volume: 0.01)])
    func anUnknownStateDoesNotBlock(output: VoiceOutput) throws {
        #expect(output.problem == nil)
        rig.output = output
        rig.listen()
        try rig.startReply("One.")
        rig.tick(at: 0.1)
        rig.played()
        #expect(outcomes == [ReplyOutcome(end: .finished)])
    }

    // MARK: The speaker is lost during the reply

    private func startOnTheDeskSpeaker() throws {
        rig.output = VoiceOutput(name: Self.name, isPresent: true, isMuted: false, volume: 0.8)
        rig.listen()
        try rig.startReply("One.")
    }

    @Test func aLostSpeakerIsNamedWhenAnotherOneTookOver() throws {
        try startOnTheDeskSpeaker()
        rig.output = VoiceOutput(name: "Built-in Speaker", isPresent: true, isMuted: false, volume: 0.5)
        rig.tick(at: 0.1)
        #expect(outcomes.isEmpty, "the player has not lost anything yet")
        rig.played(wasHeard: false)
        #expect(isUnheard(.outputChanged(Self.name)))
        #expect(outcomes.first?.unheard?.localizedDescription == "Desk Speaker is no longer the sound output.")
    }

    @Test func aLostSpeakerIsNamedWhenTheNextOneIsMuted() throws {
        try startOnTheDeskSpeaker()
        rig.output = VoiceOutput(name: "Built-in Speaker", isPresent: true, isMuted: true)
        rig.tick(at: 0.1)
        #expect(isUnheard(.outputChanged(Self.name)))
    }

    /// The tick or the player can be the first to notice.
    @Test(arguments: [true, false]) func aLostSpeakerIsNamedWhenNoneIsLeft(tickIsFirst: Bool) throws {
        try startOnTheDeskSpeaker()
        rig.output = VoiceOutput(isPresent: false)
        if tickIsFirst { rig.tick(at: 0.1) } else { rig.played(wasHeard: false) }
        #expect(isUnheard(.noOutput(Self.name)))
        #expect(outcomes.first?.unheard?.localizedDescription == "Desk Speaker is no longer connected.")
    }

    @Test func lostSoundOnTheSameSpeakerIsNoLostSpeaker() throws {
        try startOnTheDeskSpeaker()
        rig.played(wasHeard: false)
        #expect(outcomes == [ReplyOutcome(end: .playbackFailed(.init(PlaybackError.audioLost)))])
    }

    // MARK: No sound

    @Test func anEmptyStreamIsNotFinished() throws {
        rig.output = VoiceOutput(name: Self.name)
        rig.listen()
        try rig.speak("One.")
        rig.partEnds()
        #expect(isUnheard(.noSound(Self.name), failedParts: 1))
    }

    @Test func silentSamplesAreNoSound() throws {
        rig.listen()
        try rig.speak("One.")
        guard case .fetch(let part, _)? = rig.commands.last else { Issue.record("nothing was requested"); return }
        rig.perform { $0.speech(Array(repeating: 0, count: 10), for: part, at: rig.now) }
        rig.partEnds()
        rig.played()
        #expect(isUnheard(.noSound(nil), failedParts: 1))
    }

    @Test func aTextWithoutWordsIsNotFinished() throws {
        rig.listen()
        try rig.speak("---")
        #expect(isUnheard(.nothingToSay))
    }

    // MARK: Never reported as played

    @Test func soundWithoutAnEndReportEndsTheReply() throws {
        rig.output = VoiceOutput(name: Self.name)
        rig.listen()
        try rig.startReply("One.") // One second of sound.
        rig.tick(at: 5.9)
        #expect(outcomes.isEmpty)
        rig.tick(at: 6)
        #expect(isUnheard(.notPlayed(Self.name)))
    }

    @Test func aPauseAndEachReportGiveNewTime() throws {
        rig.listen()
        try rig.speak("One.")
        rig.audio(10)
        rig.audio(10)
        rig.partEnds()
        rig.move(to: 4)
        rig.played(10)
        rig.tick(at: 9.9)
        #expect(outcomes.isEmpty, "a second of sound and the margin count from 4 s on")
        rig.hear(2)
        rig.hear(2) // The reply pauses.
        rig.tick(at: 12)
        #expect(outcomes.isEmpty && rig.commands.last == .resumePlayer)
        rig.tick(at: 17.9)
        #expect(outcomes.isEmpty)
        rig.tick(at: 18)
        #expect(isUnheard(.notPlayed(nil)))
    }

    // MARK: Words

    @Test func eachReasonNamesTheDevice() {
        let reasons: [UnheardReply] = [.muted(Self.name), .volumeZero(Self.name), .noOutput(Self.name), .outputChanged(Self.name), .noSound(Self.name), .notPlayed(Self.name)]
        #expect(reasons.allSatisfy { $0.localizedDescription.contains(Self.name) })
        #expect(UnheardReply.muted(Self.name).localizedDescription == "Desk Speaker is muted.")
        #expect(UnheardReply.noOutput(nil).localizedDescription == "There is no sound output.")
        #expect(DictationError.Cause(UnheardReply.muted(Self.name)).message == "Desk Speaker is muted.")
    }

    @Test func theOutputIsKnownAtTheStart() async throws {
        let audio = FakeVoiceAudio()
        audio.output = VoiceOutput(name: Self.name, isMuted: true)
        let conversation = VoiceConversation(recognizer: FakeRecognizer(), speech: FakeSpeech(), audio: audio, clock: ManualClock())
        for await event in try await conversation.start() where event == .listening { break }
        #expect(conversation.output.problem == .muted(Self.name))
        await conversation.stop()
    }
}
