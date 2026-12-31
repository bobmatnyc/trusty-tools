import Foundation
import Testing
@testable import TrustyVoiceKit

/// Why: the user interrupts a long answer with a correction, and only a repeatable run can show what happens.
/// What: a long answer plays while its last sentence is still being made. The microphone delivers 20 ms at a time, as
/// `VoiceEngine` asks for, on a clock that only the test moves. All times are from the start of the answer. It has no
/// microphone, sound or network, so the real delay of the player, the echo and the recognizer needs a real iPhone.
struct InterruptionTests {
    /// The longest time from the user's first sound to the pause of the player.
    static let cutOff = Duration.milliseconds(150)
    /// The longest silence that a noise without words may cost the answer after its own end.
    static let falseAlarm = Duration.milliseconds(750)
    private static let correction = "Actually, give me just the first one"
    private static let quiet = 0, faint = 1, voice = 3

    /// The app's silence after a turn.
    private let rig = ConversationRig(turnSilence: .milliseconds(1_800))

    private func answer() throws {
        rig.listen()
        try rig.speak("There are three letters today.", "The first one is from the bank.", "The second one is from your sister.")
        for _ in 0..<2 {
            rig.audio(30)
            rig.partEnds()
        }
        #expect(rig.events.last == .speaking)
        #expect(rig.fetched.count == 3, "the last sentence is still being made")
        rig.forget()
    }

    /// Sound of one loudness from the present time until `end`, in milliseconds. Returns the time of the first pause.
    @discardableResult private func hear(_ loudness: Int, until end: Int) -> Duration? {
        var paused: Duration?
        while rig.now < .milliseconds(end) {
            rig.now += .milliseconds(20)
            rig.hear(Array(repeating: Float(loudness) / 100, count: 320))
            rig.perform { $0.tick(at: rig.now) }
            if paused == nil, rig.commands.contains(.pausePlayer) { paused = rig.now }
        }
        return paused
    }

    /// The rest of the old answer arrives after all.
    private func lateAnswer() {
        rig.audio(30)
        rig.partEnds()
        rig.perform { $0.offer("The third one is a bill.", to: rig.reply, at: rig.now) }
        rig.perform { $0.closeReply(rig.reply, at: rig.now) }
    }

    private var plays: Int { rig.commands.filter { if case .play = $0 { true } else { false } }.count }

    @Test func aCorrectionStopsTheAnswerAndIsHandedOutOnce() throws {
        try answer()
        hear(Self.quiet, until: 1_000)
        let paused = try #require(hear(Self.voice, until: 1_500))
        #expect(paused - .milliseconds(1_000) <= Self.cutOff)
        let request = rig.request
        request.say("Actually")
        #expect(rig.commands == [.pausePlayer, .cancelFetch, .stopPlayer], "the first word ends it at once")
        #expect(rig.replyEnds == [.interruptedByUser])
        #expect(rig.events.contains(.listening))
        hear(Self.voice, until: 2_000)
        request.say("Actually, give me")
        lateAnswer()
        hear(Self.voice, until: 2_500)
        request.say("Actually, give me just the")
        hear(Self.voice, until: 2_900)
        request.say(Self.correction)
        #expect(request.heard.filter { $0 == Self.voice }.count == 95, "every sound of the 1.9 s from the first one on")
        hear(Self.quiet, until: 6_000)
        #expect(rig.turns == [VoiceTurn(text: Self.correction)], "no mark, so the app sends it without a tap")
        lateAnswer()
        hear(Self.quiet, until: 9_000)
        #expect(rig.turns.count == 1)
        #expect(plays == 0)
        #expect(rig.fetched.isEmpty)
        #expect(!rig.commands.contains(.resumePlayer))
        // It listens, and the answer to the correction plays.
        rig.forget()
        try rig.startReply("The first one is from the bank.")
        #expect(plays == 1)
        rig.played()
        rig.move(to: 11)
        hear(Self.voice, until: 11_500)
        rig.request.say("thanks")
        hear(Self.quiet, until: 14_000)
        #expect(rig.turns.map(\.text) == ["thanks"])
    }

    /// The answer arrives in the middle of the correction, or while the last words are awaited.
    @Test(arguments: [700, 2_500]) func aCorrectionBeforeTheAnswerReplacesIt(arrival: Int) throws {
        rig.listen()
        hear(Self.voice, until: 500)
        rig.request.say("Actually, give")
        hear(arrival < 1_000 ? Self.voice : Self.quiet, until: arrival)
        rig.forget()
        try rig.speak("There are three letters today.", "The first one is from the bank.")
        rig.audio(30)
        if arrival < 1_000 { hear(Self.voice, until: 1_000) }
        rig.request.say(Self.correction)
        hear(Self.quiet, until: 6_000)
        lateAnswer()
        hear(Self.quiet, until: 9_000)
        #expect(rig.turns == [VoiceTurn(text: Self.correction)])
        #expect(rig.replyEnds == [.replaced])
        #expect(plays == 0 && !rig.events.contains(.speaking), "not a single sound of it")
    }

    @Test func aCoughBeforeTheAnswerOnlyDelaysIt() throws {
        rig.listen()
        hear(Self.voice, until: 300)
        try rig.speak("There are three letters today.")
        rig.audio(30)
        #expect(plays == 0)
        hear(Self.quiet, until: 2_400)
        #expect(plays == 1)
        #expect(rig.replyEnds.isEmpty && rig.turns.isEmpty)
    }

    @Test func aCoughPausesTheAnswerOnly() throws {
        try answer()
        hear(Self.quiet, until: 1_000)
        let paused = hear(Self.voice, until: 1_200)
        #expect(paused != nil)
        while !rig.commands.contains(.resumePlayer), rig.now < .seconds(5) { hear(Self.quiet, until: Int(rig.now / .milliseconds(1)) + 20) }
        #expect(rig.now - .milliseconds(1_200) <= Self.falseAlarm)
        #expect(rig.commands == [.pausePlayer, .resumePlayer])
        // The answer goes on to its end.
        rig.audio(30)
        rig.partEnds()
        #expect(plays == 1)
        rig.played(90)
        #expect(rig.replyEnds == [.finished])
        hear(Self.quiet, until: 9_000)
        #expect(rig.turns.isEmpty)
    }

    @Test func aShortStopEndsTheAnswerForGood() throws {
        try answer()
        hear(Self.quiet, until: 1_000)
        let paused = try #require(hear(Self.voice, until: 1_350))
        #expect(paused - .milliseconds(1_000) <= Self.cutOff)
        hear(Self.quiet, until: 1_500)
        rig.request.say("Stop")
        #expect(rig.replyEnds == [.interruptedByUser])
        lateAnswer()
        hear(Self.quiet, until: 6_000)
        #expect(plays == 0)
        #expect(!rig.commands.contains(.resumePlayer))
        // Nothing proves who said it, so the app keeps it as a card.
        #expect(rig.turns == [VoiceTurn(text: "Stop", mayBeEcho: true)])
        #expect(rig.core.phase == .listening)
    }

    @Test func theEchoOfTheAnswerStartsNoTurn() throws {
        try answer()
        hear(Self.faint, until: 1_000)
        #expect(rig.commands.isEmpty, "a faint echo does not even pause it")
        // A loud echo sounds on for 0.3 s after the pause.
        #expect(hear(Self.voice, until: 1_420) != nil)
        rig.request.say("the first one is")
        hear(Self.quiet, until: 3_000)
        #expect(rig.commands == [.pausePlayer, .resumePlayer])
        rig.audio(30)
        rig.partEnds()
        rig.played(90)
        #expect(rig.replyEnds == [.finished])
        hear(Self.faint, until: 3_300) // The last sound in the room.
        hear(Self.quiet, until: 9_000)
        #expect(rig.turns.isEmpty)
    }
}
