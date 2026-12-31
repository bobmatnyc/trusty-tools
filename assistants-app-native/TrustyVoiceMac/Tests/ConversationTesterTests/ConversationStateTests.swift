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
    static let all: [ConversationState.Phase] = [.needsPairing, .off, .error("No network")] + running

    // MARK: Words and form

    @Test func eachPhaseHasItsWords() {
        #expect(Self.all.map { make($0).title } == [
            "Not paired", "Off", "Not running", "Opening the microphone…", "Listening", "Thinking", "Speaking",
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
    }

    @Test(arguments: ConversationStateTests.all) func anOpenMicrophoneAlwaysHasStop(phase: ConversationState.Phase) {
        #expect(make(phase, isOpen: true).buttons == [.stop])
        #expect(make(phase, isOpen: true).page == .running)
    }

    /// The page with Start is the page with the lines, and they name every place that a text goes to.
    @Test func startIsOnlyOnThePageThatSaysWhereTheTextsGo() {
        for phase in Self.all { #expect(make(phase).buttons.contains(.start) == (make(phase).page == .beforeStart), "\(phase)") }
        let text = ConversationTexts.before.joined(separator: " ")
        for word in ["on this Mac", "stays here", "provider of its model", "OpenAI", "saved in Trusty Assistants", "8 to 12 US cents per turn"] {
            #expect(text.contains(word), "\(word)")
        }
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
