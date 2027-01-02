import AppKit
import SoundScope
import SwiftUI
import Testing
@testable import VoiceMacCore

/// The modes of Full: their list, their keys, what is saved, and that a change of the mode touches nothing else.
@MainActor struct FullSectionTests {
    let rig = Rig()

    @Test func theModesHaveTheirNamesOrderAndKeys() {
        let names = FullSection.allCases.map(\.name), keys = FullSection.allCases.map(\.key)
        #expect(names == ["Voice Typing", "Sound File", "History", "Words", "Conversation", "Meeting"])
        #expect(keys == ["1", "2", "3", "4", "5", "6"])
        #expect(FullSection.finished + FullSection.beta == FullSection.allCases, "the list and the keys have one order")
        #expect(FullSection.beta.map(\.name) == ["Conversation", "Meeting"] && FullSection.beta.compactMap(\.tester) == BetaTester.allCases)
    }

    @Test func eachModeHasASymbolOfItsOwnThatMacOSKnows() {
        #expect(Set(FullSection.allCases.map(\.symbol)).count == 6)
        for section in FullSection.allCases {
            #expect(NSImage(systemSymbolName: section.symbol, accessibilityDescription: nil) != nil, "\(section.symbol)")
        }
    }

    @Test func theArrowKeysStopAtBothEnds() {
        #expect(FullSection.dictation.moved(by: 1) == .file && FullSection.words.moved(by: 1) == .conversation)
        #expect(FullSection.conversation.moved(by: -1) == .words)
        #expect(FullSection.dictation.moved(by: -1) == .dictation && FullSection.meeting.moved(by: 1) == .meeting)
    }

    @Test func oneRowShowsTheFocus() {
        func rows(_ focused: FullSection?, isListFocused: Bool) -> [FullSection] {
            FullSection.allCases.filter { ModeList.showsFocus($0, chosen: .file, focusedRow: focused, isListFocused: isListFocused) }
        }
        #expect(rows(.words, isListFocused: true) == [.words] && rows(.words, isListFocused: false) == [.words], "a row reached with Tab")
        #expect(rows(nil, isListFocused: true) == [.file])
        #expect(rows(nil, isListFocused: false).isEmpty)
    }

    @Test func anOldSavedValueStillOpensAMode() {
        let old: [(String?, FullSection)] = [("dictation", .dictation), ("file", .file), ("history", .history), ("words", .words),
                                             ("beta", .conversation), (nil, .dictation), ("", .dictation), ("unknown", .dictation)]
        for (value, section) in old { #expect(FullSection.saved(value) == section, "\(value ?? "nothing")") }
        for section in FullSection.allCases { #expect(FullSection.saved(section.rawValue) == section) }
    }

    @Test func theModeIsReadBack() throws {
        rig.app.show(.meeting)
        #expect(Rig(store: rig.store).app.section == .meeting)
        rig.app.openHistory()
        #expect(Rig(store: rig.store).app.section == .history)
        let name = "FullSectionTests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        #expect(DefaultsStore(defaults).section == .dictation)
        DefaultsStore(defaults).section = .words
        #expect(DefaultsStore(defaults).section == .words)
        // Build 19 saved only Mini or Full.
        defaults.removeObject(forKey: "fullSection")
        defaults.set("full", forKey: "viewMode")
        #expect(DefaultsStore(defaults).viewMode == .full && DefaultsStore(defaults).section == .dictation)
    }

    @Test func aChangeOfTheModeDoesNotStopARecording() async {
        rig.app.switchView(to: .full)
        await rig.record()
        let start = rig.app.recordingStart
        for section in FullSection.allCases {
            rig.app.choose(section)
            #expect(rig.app.section == section && rig.app.isFullVisible)
            #expect(rig.app.phase == .recording && rig.microphone.isOpen && rig.microphone.starts == 1)
        }
        #expect(rig.app.recordingStart == start)
        await rig.optionW()
        #expect(rig.mac.fields[1]?.text == "secret words" && rig.mac.presses == 1)
    }

    @MainActor private final class Ends { var all: [TesterEnd] = [] }

    @Test(arguments: BetaTester.allCases) func aChangeOfTheModeDoesNotEndAMeetingOrAConversation(tester: BetaTester) {
        let ends = Ends()
        rig.app.switchView(to: .full)
        let isTaken = rig.app.desk.take(tester) { ends.all.append($0) }
        #expect(isTaken)
        for section in FullSection.allCases { rig.app.choose(section) }
        #expect(rig.app.desk.holder == tester && ends.all.isEmpty)
        rig.app.switchView(to: .mini)
        #expect(ends.all == [.fullClosed], "only leaving Full asks it to end")
    }

    @Test func aLargerTextSizeGivesLargerLetters() {
        #expect(ModeText.points(.small, .large) == 11 && ModeText.points(.medium, .large) == 13 && ModeText.points(.large, .large) == 15)
        #expect(ModeText.points(.medium, .xxLarge) == 17 && ModeText.points(.large, .xSmall) == 15)
        #expect(ModeText.points(.medium, .accessibility5) == FullLayout.listText.upperBound)
    }

    private func contrast(_ one: SIMD3<Double>, _ other: SIMD3<Double>) -> Double {
        func light(_ colour: SIMD3<Double>) -> Double {
            func linear(_ part: Double) -> Double { part <= 0.04045 ? part / 12.92 : pow((part + 0.055) / 1.055, 2.4) }
            return 0.2126 * linear(colour.x) + 0.7152 * linear(colour.y) + 0.0722 * linear(colour.z)
        }
        return (max(light(one), light(other)) + 0.05) / (min(light(one), light(other)) + 0.05)
    }

    /// `inactive` is the window that is not active. 0.92 and 0.2 are the window itself in light and dark, where "Recording" stands.
    @Test(arguments: [ColorScheme.light, .dark]) func everyLabelHasEnoughContrast(scheme: ColorScheme) {
        for hasMoreContrast in [false, true] {
            let colors = ModeColors.of(scheme, hasMoreContrast: hasMoreContrast), least = hasMoreContrast ? 7 : 4.5
            let window = SIMD3<Double>(repeating: scheme == .dark ? 0.2 : 0.92)
            #expect(contrast(colors.text, colors.ground) >= least)
            #expect(contrast(colors.quiet, colors.ground) >= least)
            #expect(contrast(colors.chosenText, colors.chosen) >= least)
            #expect(contrast(colors.inactiveText, colors.inactive) >= least)
            #expect(contrast(colors.live, window) >= 4.5)
        }
    }
}
