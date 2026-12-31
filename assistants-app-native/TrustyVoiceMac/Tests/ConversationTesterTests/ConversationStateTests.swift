import Foundation
import Testing
@testable import ConversationTester

/// The words and the buttons of each state, without a view.
struct ConversationStateTests {
    private func make(_ phase: ConversationState.Phase, isOpen: Bool = false) -> ConversationState {
        var state = ConversationState(phase: phase)
        state.isMicrophoneOpen = isOpen
        return state
    }

    static let running: [ConversationState.Phase] = [.opening, .listening, .waiting, .speaking, .pausedByOtherApp, .closing]
    static let all: [ConversationState.Phase] = [.needsPairing, .off, .error("No network"), .locked, .connecting, .revoked] + running

    // MARK: Words and form

    @Test func eachPhaseHasItsWords() {
        #expect(Self.all.map { make($0).title } == [
            "Not paired", "Off", "Not running", "Locked", "Connecting…", "No longer accepted", "Opening the microphone…", "Listening", "Thinking", "Speaking",
            "Paused: another app is recording", "Closing the microphone…"
        ])
        #expect(make(.error(" No network ")).detail == "No network.")
        #expect(make(.pausedByOtherApp).detail == "What you say now is not sent.")
    }

    /// Without colour the symbols still tell the phases apart. The hourglass is for both waits, whose words differ.
    @Test func eachPhaseHasItsForm() {
        #expect(Set(Self.all.map { make($0).symbol }).count == Self.all.count - 1)
        #expect(make(.off).microphoneSymbol != make(.off, isOpen: true).microphoneSymbol)
    }

    @Test func speakingOverTheAnswerIsSaidOnlyWhileItSpeaks() {
        let line = "Speak over it to stop the answer."
        #expect(Self.all.filter { make($0).detail == line } == [.speaking])
    }

    @Test(arguments: ConversationStateTests.all) func theMicrophoneIsAlwaysTold(phase: ConversationState.Phase) {
        #expect(make(phase, isOpen: true).spokenState.hasPrefix("Microphone open. \(make(phase).title)"))
        #expect(make(phase).spokenState.hasPrefix("Microphone closed. \(make(phase).title)"))
    }

    // MARK: Buttons

    @Test func thereIsOneStartOrOneStop() {
        #expect(make(.off).buttons == [.start])
        #expect(make(.error("No network")).buttons == [.start])
        for phase in Self.running { #expect(make(phase).buttons == [.stop], "\(phase)") }
        #expect(Self.running.filter { !make($0).isStopEnabled } == [.closing])
        #expect(Self.all.allSatisfy { make($0, isOpen: true).isStopEnabled }, "an open microphone can always be stopped")
    }

    @Test(arguments: ConversationStateTests.all) func anOpenMicrophoneAlwaysHasStop(phase: ConversationState.Phase) {
        #expect(make(phase, isOpen: true).buttons == [.stop])
        #expect(make(phase, isOpen: true).page == .running)
    }

    @Test func theSessionHasItsButtons() {
        var state = make(.locked)
        #expect(state.page == .link && state.buttons == [.unlock, .removePairing])
        state.canUseTouchID = false
        #expect(state.buttons == [.removePairing] && state.detail == ConversationTexts.noTouchID)
        #expect(make(.connecting).buttons == [.cancelPairing] && make(.revoked).buttons == [.removePairing])
        state = make(.off)
        state.isPaired = true
        #expect(state.buttons == [.start, .removePairing])
        state.offersEchoChoice = true
        #expect(state.buttons == [.tryAgain, .headphones, .noInterruption, .removePairing])
    }

    @Test func withoutInterruptionThePageDoesNotPromiseIt() {
        var state = make(.speaking)
        state.canInterrupt = false
        #expect(state.detail == "Wait for its end, then speak. Speaking over it does nothing now.")
    }

    /// The page with Start is the page with the lines, and they name every place that a text goes to.
    @Test func startIsOnlyOnThePageThatSaysWhereTheTextsGo() {
        for phase in Self.all { #expect(make(phase).buttons.contains(.start) == (make(phase).page == .beforeStart), "\(phase)") }
        let text = make(.off).linesBeforeStart.joined(separator: " ")
        for word in ["on this Mac", "stays here", "provider of its model", "OpenAI", "saved in Trusty Assistants", "It costs money."] {
            #expect(text.contains(word), "\(word)")
        }
    }

    @Test func thePriceAndTheLimitComeFromTheState() {
        var state = make(.off)
        let plain = state.linesBeforeStart
        #expect(plain.suffix(2) == [
            "It costs money.",
            "New conversations stop after a daily limit for the Marin voice, on all your devices together. A running conversation may finish."
        ])
        #expect(!plain.joined().contains(where: \.isNumber))
        state.centsPerTurn = 8...12
        state.dailyLimit = 20
        #expect(state.linesBeforeStart.suffix(2) == [
            "It costs money. Estimated: about 8 to 12 US cents per turn.",
            "New conversations stop after $20 of Marin voice in one day, on all your devices together. A running conversation may finish."
        ])
        #expect(ConversationTexts.limit(12.5).contains("after $12.50 of"))
        #expect(ConversationTexts.limit(.nan) == ConversationTexts.limit(nil) && ConversationTexts.limit(0) == ConversationTexts.limit(nil))
    }

    @Test func thePairingTellsWhatTheKeyCanDoAndWhatTheAppDoes() {
        let names = ConversationTexts.pairingAllows.map(\.name)
        #expect(names == ["Read", "Chats", "Messages", "Answers", "Marin and services", "About you",
                          "Only with a switch in Paired Devices, both off at first"])
        let list = ConversationTexts.pairingAllows.map(\.line).joined(separator: " ")
        for word in ["every saved chat", "rename and delete", "send messages and files", "a \"yes\" sent with this key approves", "answer or dismiss questions",
                     "run a Shortcut", "Marin voice", "background service", "your profile", "have cost", "accounts", "workspace files"] {
            #expect(list.contains(word), "\(word)")
        }
        #expect(ConversationTexts.pairingLimits.contains("cannot change your settings"))
        #expect(ConversationTexts.pairingUse.contains("It does not send a spoken \"yes\""))
        #expect(ConversationTexts.pairingUse.contains("only to open a chat with your default assistant, which it continues"))
        #expect(!(ConversationTexts.before + [ConversationTexts.pairingUse]).contains { $0.contains("new chat") }, "a later Start opens none")
        for text in [ConversationTexts.touchIDNext, ConversationTexts.approval("AB12")] {
            #expect(text.contains("with Touch ID in Trusty Assistants on this Mac"))
        }
    }

    /// The page and the link have one text.
    @Test func thePairingTextIsInOnePlace() {
        let parts = [ConversationTexts.pairingIntro] + ConversationTexts.pairingAllows.map(\.line)
            + [ConversationTexts.pairingLimits, ConversationTexts.pairingUse]
        #expect(PairingText.access.components(separatedBy: "\n") == parts)
    }

    @Test func aPastedLinkIsTakenOnce() {
        var link = PastedLink(text: " sample-link\n")
        let first = link.take()
        #expect(first == "sample-link" && link.text.isEmpty)
        let second = link.take()
        #expect(second == nil)
        #expect(PastedLink.life <= .seconds(300))
    }

    @Test func aPastedLinkGoesWithItsField() {
        func isKept(_ change: (inout ConversationState) -> Void) -> Bool {
            var link = PastedLink(text: "sample-link"), state = make(.needsPairing)
            change(&state)
            link.drop(ifUselessIn: state)
            return !link.text.isEmpty
        }
        #expect(isKept { _ in })
        #expect(!isKept { $0.canUseTouchID = false })
        #expect(!isKept { $0.pairing = .confirm(address: "mac.example") })
        #expect(!isKept { $0.phase = .off })
    }

    @Test func anErrorIsAnnouncedAlsoWithAnOpenMicrophone() {
        #expect(make(.error("No network"), isOpen: true).announcement == "Microphone open. Not running. No network.")
        #expect(make(.error("No network")).announcement == "Microphone closed. Not running. No network.")
        #expect(Self.running.allSatisfy { make($0, isOpen: true).announcement == nil })
    }

    @Test func pairingGoesFromTheCodeToTouchIDToTheApproval() {
        var pairing = make(.needsPairing)
        #expect(pairing.page == .pairing && pairing.buttons == [.useCode])
        pairing.pairing = .confirm(address: "mac.example")
        #expect(pairing.buttons == [.pair, .cancelPairing])
        #expect(ConversationTexts.confirm("mac.example").contains("mac.example"))
        pairing.pairing = .approval(fingerprint: "AB12 CD34")
        #expect(pairing.buttons == [.cancelPairing])
        #expect(ConversationTexts.approval("AB12 CD34").contains("AB12 CD34"))
    }

    /// The list is longer than the window, so the head has the answer for each step.
    @Test func theHeadSaysWhetherPairingIsPossible() {
        var pairing = make(.needsPairing)
        #expect(pairing.detail?.hasPrefix("You can pair now with Touch ID.") == true && pairing.detail?.contains("field for the code") == true)
        #expect(pairing.spokenState.contains("You can pair now"), "VoiceOver hears it too")
        pairing.canUseTouchID = false
        #expect(pairing.detail == "\(ConversationTexts.noTouchID) \(ConversationTexts.fieldLater)")
        pairing.pairing = .confirm(address: "mac.example")
        #expect(pairing.detail == ConversationTexts.noTouchID)
        pairing.canUseTouchID = true
        #expect(pairing.detail?.contains("Check the address below the list") == true)
        pairing.pairing = .approval(fingerprint: "AB12 CD34")
        #expect(pairing.detail?.contains("characters to compare stand below") == true)
        #expect(make(.needsPairing, isOpen: true).detail == nil, "that page has no list")
    }

    @Test func withoutTouchIDNothingCanBePaired() {
        var pairing = make(.needsPairing)
        pairing.canUseTouchID = false
        #expect(pairing.buttons.isEmpty)
        pairing.pairing = .confirm(address: "mac.example")
        #expect(pairing.buttons == [.cancelPairing])
    }

    // MARK: Turns

    @Test func eachMarkSaysWhatBecameOfTheText() {
        func line(_ mark: ConversationState.Turn.Mark?) -> String? {
            ConversationState.Turn(id: 1, speaker: .assistant, text: "A sample", mark: mark).line
        }
        #expect(line(nil) == nil)
        #expect(line(.ownVoice) == "Not sent: this may be my own voice.")
        #expect(line(.notSent(reason: "The Mac is away")) == "Not sent. The Mac is away.")
        #expect(line(.notConfirmed)?.hasPrefix("Not confirmed: ") == true)
        #expect(line(.noAnswer(reason: "The Mac is away")) == "Sent, but no whole answer came. The Mac is away.")
        #expect(line(.stopped) == "Stopped before its end.")
        #expect(line(.marinUnavailable(reason: "No sound came in time")) == "Marin is unavailable: No sound came in time. The answer is written here.")
        #expect(line(.notSpokenToEnd) == "Not spoken to its end. The answer is written here.")
    }

    @Test func voiceOverHearsTheSpeakerTheTextAndTheMark() {
        let turn = ConversationState.Turn(id: 1, speaker: .user, text: "A sample", mark: .ownVoice)
        #expect(turn.spoken == "You: A sample. Not sent: this may be my own voice.")
    }

    /// She is the only voice. No text may promise another one.
    @Test func noTextPromisesALocalVoice() {
        let marks: [ConversationState.Turn.Mark] = [.marinUnavailable(reason: "No sound came"), .notSpokenToEnd, .stopped]
        let texts: [String] = ConversationTexts.before
            + marks.compactMap { ConversationState.Turn(id: 1, speaker: .assistant, text: "", mark: $0).line }
            + Self.all.flatMap { [make($0).title, make($0).detail ?? ""] }
        for text in texts { #expect(!text.contains("Apple") && !text.contains("read back"), "\(text)") }
    }

    // MARK: Cost and level

    @Test func theCostIsAnEstimateOrNothing() {
        func line(_ turns: Int, _ dollars: Double) -> String? {
            var state = make(.listening)
            state.cost = .init(turns: turns, dollars: dollars)
            return state.costLine
        }
        #expect(make(.listening).costLine == nil)
        #expect(line(1, 0.1) == "1 turn. Estimate, not a bill: about US$0.10.")
        #expect(line(12, 1.234) == "12 turns. Estimate, not a bill: about US$1.23.")
        #expect(line(1, 0.004) == "1 turn. Estimate, not a bill: less than US$0.01.")
        #expect(line(0, 0.1) == nil && line(2, 0) == nil && line(2, .nan) == nil && line(2, -1) == nil)
    }

    @Test func theMeterFillsOnlyWhileTheMicrophoneIsOpen() {
        func bars(_ level: Double, isOpen: Bool = true) -> Int {
            var state = make(.listening, isOpen: isOpen)
            state.level = level
            return state.fullBars
        }
        #expect([0, 0.01, 0.5, 1, 7, -1, .nan].map { bars($0) } == [0, 1, 3, 5, 5, 0, 0])
        #expect(bars(1, isOpen: false) == 0)
    }

    // MARK: Colours

    @Test(arguments: [ConversationColors.light, .dark]) func everyTextAndButtonHasEnoughContrast(colors: ConversationColors) {
        for ink in [colors.text, colors.quiet, colors.warning, colors.live] { #expect(ink.contrast(with: colors.ground) >= 4.5, "\(ink)") }
        for ink in [colors.start, colors.stop, colors.off] { #expect(ink.contrast(with: colors.onButton) >= 4.5, "\(ink)") }
        // The measure itself: black on white is 21, and a known weak grey fails.
        #expect(abs(Ink(0x000000).contrast(with: Ink(0xFFFFFF)) - 21) < 0.01)
        #expect(Ink(0x999999).contrast(with: Ink(0xFFFFFF)) < 4.5)
    }
}
