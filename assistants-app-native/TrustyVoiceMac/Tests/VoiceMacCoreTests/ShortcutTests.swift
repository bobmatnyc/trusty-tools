import Foundation
import Testing
@testable import VoiceMacCore

struct ShortcutTests {
    @Test func namesFollowTheMenus() {
        let all = Shortcut(keyCode: 13, keyLabel: "W", modifiers: [.command, .shift, .option, .control])
        #expect(all.symbols == "⌃⌥⇧⌘W")
        #expect(Shortcut.controlW.spoken == "Control-W")
    }

    @Test func unusableShortcutsAreNamed() {
        #expect(Shortcut.optionW.problem == nil)
        #expect(Shortcut(keyCode: 13, keyLabel: "W", modifiers: .shift).problem != nil)
        #expect(Shortcut(keyCode: 53, keyLabel: "Esc", modifiers: .control).problem != nil)
        // The app's own Command-V would start a recording.
        #expect(Shortcut(keyCode: 9, keyLabel: "V", modifiers: .command).problem != nil)
    }
}

@MainActor struct ShortcutEditingTests {
    @Test func editingWhileRecordingStopsAndTypesNothing() async {
        let rig = Rig()
        await rig.record()
        rig.app.editShortcut()
        #expect(rig.keys.keys.isEmpty)
        rig.app.pressDraftKey(13, label: "W", modifiers: .option)
        rig.app.pressDraftKey(53, label: "Esc", modifiers: [])
        rig.app.toggle()
        #expect(rig.app.phase == .recording)
        #expect(rig.mac.presses == 0)
        rig.app.pressDraftKey(14, label: "E", modifiers: .control)
        rig.app.saveDraft()
        #expect(rig.app.phase == .recording)
        #expect(!rig.keys.press(13, .option))
        #expect(rig.keys.keys[.cancel] != nil)
        #expect(rig.keys.press(14, .control))
        await rig.app.settle()
        #expect(rig.mac.fields[1]?.text == "secret words")
    }

    @Test func modifiersAndKeyAreChosenApart() {
        let rig = Rig()
        rig.app.editShortcut()
        rig.app.toggleDraftModifier(.option)
        #expect(rig.app.draftProblem != nil)
        rig.app.saveDraft()
        #expect(rig.app.draft != nil)
        rig.app.toggleDraftModifier(.command)
        rig.app.toggleDraftModifier(.shift)
        rig.app.pressDraftKey(2, label: "D", modifiers: [])
        rig.app.saveDraft()
        #expect(rig.app.shortcut == Shortcut(keyCode: 2, keyLabel: "D", modifiers: [.command, .shift]))
    }

    @Test func leavingTheEditorKeepsTheOldKey() {
        let rig = Rig()
        rig.app.editShortcut()
        rig.app.pressDraftKey(2, label: "D", modifiers: .control)
        rig.app.cancelDraft()
        #expect(rig.app.shortcut == .optionW)
        #expect(rig.keys.keys[.toggle]?.modifiers == .option)
    }

    @Test func aChosenShortcutIsUsedAfterARelaunch() async {
        let store = FakeStore()
        let first = Rig(store: store)
        first.app.editShortcut()
        first.app.pressDraftKey(13, label: "W", modifiers: .control)
        first.app.saveDraft()
        let second = Rig(store: store)
        #expect(!second.keys.press(13, .option))
        #expect(second.keys.press(13, .control))
        await second.app.settle()
        #expect(second.app.phase == .recording)
    }

    @Test func savedSettingsAreReadBack() throws {
        let name = "VoiceMacCoreTests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        #expect(DefaultsStore(defaults).shortcut == .optionW)
        #expect(!DefaultsStore(defaults).clashNoteAnswered)
        DefaultsStore(defaults).shortcut = .controlW
        DefaultsStore(defaults).clashNoteAnswered = true
        #expect(DefaultsStore(defaults).shortcut == .controlW)
        #expect(DefaultsStore(defaults).clashNoteAnswered)
    }

    @Test func aRefusedShortcutOffersAnother() {
        let rig = Rig { $0.refused = [FakeHotKeys.name(13, .option)] }
        #expect(rig.app.isShortcutRefused)
        #expect(rig.app.isPaneVisible)
        #expect(rig.app.suggestion == .controlW)
        rig.app.useSuggestion()
        #expect(!rig.app.isShortcutRefused)
        #expect(rig.keys.keys[.toggle]?.modifiers == .control)
        #expect(rig.store.shortcut == .controlW)
    }

    @Test func aRefusedChoiceIsNotSaved() {
        let rig = Rig { $0.refused = [FakeHotKeys.name(13, .control)] }
        rig.app.useSuggestion()
        #expect(rig.app.draftProblem != nil)
        #expect(rig.store.shortcut == .optionW)
        rig.app.saveDraft()
        #expect(rig.app.draft != nil)
        rig.app.cancelDraft()
        #expect(rig.keys.keys[.toggle]?.modifiers == .option)
    }

    @Test func aFreedShortcutWorksWhenThePaneOpens() {
        let rig = Rig { $0.refused = [FakeHotKeys.name(13, .option)] }
        rig.keys.refused = []
        rig.app.openPane()
        #expect(!rig.app.isShortcutRefused)
        #expect(rig.keys.keys[.toggle] != nil)
    }

    @Test func theFirstStartSaysThatSuperwhisperMayReact() {
        let store = FakeStore()
        store.clashNoteAnswered = false
        let rig = Rig(store: store)
        #expect(rig.app.showsClashNote)
        #expect(rig.app.isPaneVisible)
        rig.app.keepShortcut()
        #expect(!rig.app.isPaneVisible)
        #expect(!Rig(store: store).app.showsClashNote)
    }
}
