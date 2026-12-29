import Testing
@testable import VoiceMacCore

/// The search for late fields meets the windows of this app, such as the transcript with its name fields.
@MainActor struct OwnWindowTests {
    let rig = Rig()

    init() {
        rig.mac.kind = .own
        rig.mac.focused = nil
        rig.mac.own = [1]
    }

    /// The user starts without a field and clicks a speaker label in the first second. On a busy Mac the search first looks
    /// after the stop, and a stop by Voice Control may count as no input at all.
    @Test(arguments: [0, 1]) func aNameFieldOpenedAfterTheStartGetsNoWords(inputsOfTheStop: Int) async {
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        rig.mac.focused = 1
        rig.mac.inputCount += 1
        await rig.app.settle()
        #expect(rig.app.phase == .recording)
        rig.mac.inputCount += inputsOfTheStop
        rig.keys.press(13, .option)
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .noField))
        #expect(rig.app.missingField == .lateAfterInput)
        #expect(rig.mac.fields[1]?.text.isEmpty == true)
        #expect(rig.mac.presses == 0)
        #expect(rig.mac.hasOldClipboard)
    }

    /// Spotlight can tell its field a moment late, while this app still counts as the one in front.
    @Test func aLateFieldWithoutAClickIsUsedAndTheAppNeverAsksItself() async {
        rig.keys.press(13, .option)
        rig.mac.focused = 2
        await rig.app.settle()
        await rig.optionW()
        #expect(rig.mac.fields[2]?.text == "secret words")
        #expect(rig.mac.presses == 1)
        #expect(rig.mac.switches.isEmpty)
        #expect(AppKind.own.looks == 20)
    }

    @Test func aNameFieldOpenAtTheStartGetsTheWordsOnce() async {
        rig.mac.focused = 1
        await rig.record()
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words")
        #expect(rig.mac.presses == 1)
        #expect(rig.mac.switches.isEmpty)
    }
}
