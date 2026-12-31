import Testing
@testable import VoiceMacCore

@MainActor struct VocabularyDictationTests {
    let rig: Rig

    /// "secret words" is what the fake engines hear.
    init() throws {
        let store = FakeVocabularyStore()
        store.saved = try vocabulary([("Sekret-Wörter", ["secret words"]), ("Kat", ["cat"])])
        rig = Rig(vocabulary: store)
    }

    @Test(arguments: EngineID.allCases) func theFieldAndTheListGetTheRightSpelling(engine: EngineID) async {
        rig.app.chooseEngine(engine)
        await rig.app.settle()
        await rig.record()
        await rig.optionW()
        #expect(rig.app.engine == engine && rig.app.phase == .idle)
        #expect(rig.mac.fields[1]?.text == "Sekret-Wörter")
        #expect(rig.mac.presses == 1, "one paste and no other key")
        #expect(rig.app.lastText == "Sekret-Wörter")
        #expect(rig.mac.hasOldClipboard)
    }

    @Test func keptTextHasTheRightSpelling() async {
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        #expect(rig.app.phase == .held("Sekret-Wörter", .focusMoved))
        rig.app.copyHeldText()
        #expect(rig.mac.clipboardText == "Sekret-Wörter")
        rig.transcriber.transcript = Transcript(text: "a\ncat", isComplete: false)
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("a Kat", .stoppedEarly))
    }

    /// Whisper is not sure of it, so it waits in the pane.
    @Test func anUncertainTextHasTheRightSpellingToo() async {
        rig.app.chooseEngine(.whisper)
        await rig.app.settle()
        rig.whisper.transcript = Transcript(text: "a cat", isComplete: true, isUncertain: true)
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("a Kat", .uncertain))
        #expect(rig.app.lastText == "a Kat")
        #expect(rig.mac.presses == 0)
    }

    @Test func aPasswordFieldGetsNothingAndTheLogHasNoWord() async {
        rig.mac.fields[1]?.isSecure = true
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("Sekret-Wörter", .secureField))
        #expect(rig.mac.presses == 0 && rig.app.history.entries.isEmpty)
        #expect(rig.log.events == [.started, .stopped, .held(.secureField)])
    }

    @Test func aChangeCountsForTheNextTextAndNoRestartIsNeeded() async {
        await rig.record()
        rig.app.words.remove(rig.app.words.words[1].id)
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words")
    }

    @Test func aDamagedListStopsNoDictation() async {
        let store = FakeVocabularyStore()
        store.isDamaged = true
        let rig = Rig(vocabulary: store)
        await rig.record()
        await rig.optionW()
        #expect(rig.app.words.isDamaged && rig.app.phase == .idle)
        #expect(rig.mac.fields[1]?.text == "secret words")
    }
}
