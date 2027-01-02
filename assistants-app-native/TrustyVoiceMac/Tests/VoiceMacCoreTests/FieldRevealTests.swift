import Testing
@testable import VoiceMacCore

@MainActor struct FieldRevealTests {
    let rig = Rig()

    /// The field shows after the switch the app understands and that many further looks.
    private func hideField(_ kind: AppKind, understands: FieldSwitch?, looks: Int) {
        rig.mac.focused = nil
        rig.mac.hidden = 2
        rig.mac.kind = kind
        rig.mac.understood = understands
        rig.mac.looksUntilShown = looks
    }

    @Test func theAppClassDecidesHowAnAppIsAsked() {
        #expect(AppKind(principalClass: "BrowserCrApplication", bundleIdentifier: "com.openai.codex") == .chromium)
        #expect(AppKind(principalClass: nil, bundleIdentifier: "com.google.Chrome.beta") == .chromium)
        #expect(AppKind(principalClass: "AtomApplication", bundleIdentifier: "com.tinyspeck.slackmacgap") == .electron)
        #expect(AppKind(principalClass: "NSApplication", bundleIdentifier: "com.apple.TextEdit") == .other)
        #expect(AppKind(principalClass: nil, bundleIdentifier: nil) == .other)
    }

    @Test func aChromiumAppThatShowsItsFieldAtOnceGetsNoHeavySwitch() async {
        hideField(.chromium, understands: .readRole, looks: 3)
        await rig.record()
        await rig.optionW()
        #expect(rig.mac.fields[2]?.text == "secret words")
        #expect(rig.mac.switches == [.manual, .readRole])
    }

    /// Two seconds are 40 looks. A second request would start them again.
    @Test func theHeavySwitchComesOnceAndIsWaitedFor() async {
        hideField(.chromium, understands: .enhanced, looks: 50)
        await rig.record()
        await rig.optionW()
        #expect(rig.mac.fields[2]?.text == "secret words")
        #expect(rig.mac.presses == 1)
        #expect(rig.mac.switches == [.manual, .readRole, .enhanced])
    }

    @Test func otherAppsAreAskedAsBefore() async {
        hideField(.other, understands: .enhanced, looks: 0)
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .noField))
        #expect(rig.mac.switches == [.manual])
        #expect(AppKind.other.looks == 20)
    }

    @Test func aLateFieldAfterAClickIsNotUsed() async {
        hideField(.chromium, understands: .enhanced, looks: 40)
        await rig.record()
        // A click into some field, then the stop.
        rig.mac.inputCount += 2
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .noField))
        #expect(rig.app.missingField == .lateAfterInput)
        #expect(rig.mac.presses == 0)
        #expect(rig.mac.hasOldClipboard)
    }

    @Test func theStopItselfIsNotTakenForAClick() async {
        hideField(.chromium, understands: .enhanced, looks: 40)
        await rig.record()
        rig.mac.inputCount += 1
        await rig.optionW()
        #expect(rig.mac.fields[2]?.text == "secret words")
    }

    @Test func aLatePasswordFieldGetsNothing() async {
        hideField(.chromium, understands: .enhanced, looks: 40)
        rig.mac.fields[2]?.isSecure = true
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .secureField))
        #expect(rig.app.history.entries.isEmpty)
        #expect(rig.mac.presses == 0)
    }

    @Test func thePaneSaysWhyNoFieldWasFound() async {
        rig.mac.focused = nil
        await rig.record()
        await rig.optionW()
        #expect(rig.app.missingField == .noElement)
        rig.app.dismiss()
        rig.mac.focused = 1
        rig.mac.fields[1]?.isEditable = false
        await rig.record()
        await rig.optionW()
        #expect(rig.app.missingField == .notEditable(role: "AXGroup"))
        #expect(rig.mac.presses == 0)
        rig.app.dismiss()
        rig.mac.fields[1]?.isEditable = true
        await rig.record()
        #expect(rig.app.missingField == nil)
    }

    /// The first search is longer than the second one and still runs when the second one has its answer.
    @Test func anOlderSearchSaysNothingAboutANewDictation() async {
        rig.mac.fields[1]?.isEditable = false
        rig.microphone.fails = true
        await rig.record()
        #expect(rig.app.phase == .notice(.microphoneFailed))
        rig.microphone.fails = false
        rig.mac.kind = .other
        await rig.record()
        await rig.optionW()
        #expect(rig.app.missingField == .notEditable(role: "AXGroup"))
        rig.mac.app = 11
        await rig.letOthersRun()
        #expect(rig.app.missingField == .notEditable(role: "AXGroup"))
    }

    /// 80 looks of the search and one at the stop.
    @Test func aFieldThatShowsAfterTheSearchIsNamed() async {
        hideField(.electron, understands: .manual, looks: 81)
        await rig.record()
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .noField))
        #expect(rig.app.missingField == .tooLate)
        #expect(rig.mac.presses == 0)
    }

    /// The role comes from the app in front, so the log has only the kind of the cause.
    @Test func theLogNamesWhyNoFieldWasFound() async {
        rig.mac.focused = nil
        await rig.record()
        await rig.optionW()
        #expect(rig.log.events == [.started, .stopped, .held(.noField), .noField(.noElement)])
        rig.app.dismiss()
        rig.mac.focused = 1
        await rig.record()
        rig.mac.fields[1]?.isEditable = false
        rig.log.events = []
        await rig.optionW()
        #expect(rig.log.events == [.stopped, .held(.noField), .noField(.noLongerEditable)])
        let causes: [(MissingField, NoFieldCause)] = [
            (.noElement, .noElement), (.notEditable(role: "my secret"), .notEditable), (.tooLate, .tooLate),
            (.lateAfterInput, .lateAfterInput), (.otherApp, .otherApp)
        ]
        for (missing, cause) in causes { #expect(missing.cause == cause) }
    }

    @Test func theDetailShowsNoTextOfAnApp() {
        #expect(MissingField.notEditable(role: "AXGroup").line.contains("AXGroup"))
        for role in ["my secret", "AXmy secret", "AX" + String(repeating: "a", count: 40)] {
            #expect(MissingField.notEditable(role: role).line.contains("unknown role"))
        }
    }
}
