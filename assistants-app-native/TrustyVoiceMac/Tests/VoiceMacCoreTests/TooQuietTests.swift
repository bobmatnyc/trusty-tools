import LocalSpeech
import Testing
@testable import VoiceMacCore

@MainActor struct TooQuietTests {
    let rig = Rig()

    private func dictate(_ doubts: Set<Doubt>) async {
        rig.transcriber.transcript = Transcript(text: "secret words", isComplete: true, isUncertain: true,
                                                mayMissWords: doubts.contains(.noPause), doubts: doubts)
        await rig.record()
        await rig.optionW()
    }

    @Test(arguments: [
        ([.quietRecording], .tooQuiet), ([.quietPart], .tooQuiet), ([.quietRecording, .quietPart, .quietPartWithoutEnd], .tooQuiet),
        ([.quietPartWithoutEnd], .uncertain), ([.partWithoutPlace], .uncertain), ([.roundBrackets], .uncertain),
        ([.quietRecording, .roundBrackets], .uncertain), ([.quietPart, .partWithoutPlace], .uncertain),
        ([.quietRecording, .noPause], .noPause), ([], .uncertain)
    ] as [(Set<Doubt>, Reason)])
    func onlyQuietSoundAloneIsCalledTooQuiet(doubts: Set<Doubt>, reason: Reason) async {
        await dictate(doubts)
        #expect(rig.app.phase == .held("secret words", reason))
        #expect(rig.mac.presses == 0 && rig.app.history.entries.map(\.kept) == [reason])
    }

    @Test func itsWordsNameTheSoundAndNoField() async throws {
        await dictate([.quietRecording])
        let words = try #require(rig.app.heldAnnouncement)
        #expect(words.hasPrefix("Too quiet.") && words.contains("the sound was very quiet") && words.contains("Check the text"))
        #expect(!words.contains("field") && !words.contains("secret"))
        #expect(Reason.tooQuiet.line != Reason.uncertain.line)
        #expect(rig.log.events == [.started, .stopped, .held(.tooQuiet), .doubt(.quietRecording)])
    }
}
