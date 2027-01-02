import AppKit
import Testing
@testable import VoiceMacCore

/// When this app is an ordinary one, with menu bar and Dock icon.
@MainActor struct MenuBarTests {
    let rig = Rig()

    @Test func onlyFullHasAMenuBarAndADockIcon() {
        #expect(!rig.app.isOrdinaryApp(now: false) && !rig.app.isOrdinaryApp(now: true), "Mini")
        rig.app.switchView(to: .full)
        #expect(rig.app.isOrdinaryApp(now: false) && rig.app.isOrdinaryApp(now: true))
        rig.app.switchView(to: .mini)
        #expect(!rig.app.isOrdinaryApp(now: true))
        rig.app.switchView(to: .full)
        rig.app.closeView()
        #expect(!rig.app.isOrdinaryApp(now: true), "the red button")
    }

    @Test func eachWayToFullGivesTheMenuBar() {
        for section in FullSection.allCases {
            let app = Rig().app
            app.show(section)
            #expect(app.isOrdinaryApp(now: false))
        }
        let store = FakeStore()
        store.viewMode = .full
        let app = Rig(store: store).app
        #expect(app.isOrdinaryApp(now: false), "at the start")
        app.closeView()
        app.openHistory()
        #expect(app.isOrdinaryApp(now: false))
        rig.app.isChoosingFile = true
        #expect(rig.app.isOrdinaryApp(now: false) && rig.app.needsMenuBar, "the file panel, before Full opens")
        rig.app.isChoosingFile = false
        #expect(!rig.app.isOrdinaryApp(now: true), "cancelled")
    }

    @Test(arguments: [Phase.starting, .preparing, .recording, .transcribing, .inserting])
    func nothingChangesWhileADictationRuns(phase: Phase) {
        rig.app.phase = phase
        rig.app.switchView(to: .full)
        #expect(rig.app.isFullVisible)
        #expect(!rig.app.isOrdinaryApp(now: false) && rig.app.isOrdinaryApp(now: true))
        rig.app.isChoosingFile = true
        #expect(!rig.app.isOrdinaryApp(now: false))
        rig.app.isChoosingFile = false
        rig.app.switchView(to: .mini)
        #expect(!rig.app.isOrdinaryApp(now: false) && rig.app.isOrdinaryApp(now: true))
        rig.app.phase = .idle
        #expect(!rig.app.isOrdinaryApp(now: true))
    }

    @Test func fullOpenedInARecordingGetsItsMenuBarAfterTheInsertion() async {
        await rig.record()
        rig.app.switchView(to: .full)
        var atTheKeyPress: Bool?
        rig.mac.whenPressed = { [rig] in atTheKeyPress = rig.app.isOrdinaryApp(now: false) }
        #expect(!rig.app.isOrdinaryApp(now: false))
        await rig.optionW()
        #expect(atTheKeyPress == false)
        #expect(rig.mac.fields[1]?.text == "secret words" && rig.mac.presses == 1)
        #expect(rig.app.phase == .idle && rig.app.isOrdinaryApp(now: false))
    }

    /// So nothing changes in a dictation, and nothing after it.
    @Test func withFullOpenTheAppIsAnOrdinaryOneAllTheTime() async {
        rig.app.switchView(to: .full)
        for isAway in [false, true] {
            rig.app.setFullAway(isAway)
            #expect(rig.app.isOrdinaryApp(now: true) && rig.app.isOrdinaryApp(now: false))
            await rig.record()
            #expect(rig.app.phase == .recording && rig.app.isOrdinaryApp(now: true))
            await rig.optionW()
            #expect(rig.app.phase == .idle && rig.app.isOrdinaryApp(now: true))
        }
    }

    /// The editor goes on in the pane, which would lose the keyboard.
    @Test func anEditOfTheShortcutInMiniIsNotDisturbed() {
        rig.app.editShortcut()
        #expect(rig.app.isOrdinaryApp(now: true) && !rig.app.isOrdinaryApp(now: false))
        rig.app.cancelDraft()
        #expect(!rig.app.isOrdinaryApp(now: true))
    }
}

@MainActor struct MainMenuTests {
    @MainActor private final class Answers { var all: [Bool] = [] }
    let rig = Rig()

    private func make(canQuit: Bool = true, quit: @escaping @MainActor () -> Void = {}) -> MainMenu {
        MainMenu(canQuit: { canQuit }, modes: ModeLink(current: { [rig] in rig.app.menuSection }, choose: { [rig] in rig.app.choose($0) },
                                                       shortcut: { [rig] in rig.app.shortcut }), quit: quit)
    }

    private func menu(_ title: String, _ main: MainMenu) throws -> NSMenu {
        try #require(main.menu.items.first { $0.title == title }?.submenu)
    }
    private func fileMenu(_ main: MainMenu) throws -> NSMenu { try menu("File", main) }

    @Test func theModesStandInViewWithTheirKeysAndACheckMark() throws {
        let main = make(), view = try menu("View", main), lines = view.items.filter { !$0.isSectionHeader }
        let titles = view.items.map { $0.title }, keys = lines.map { $0.keyEquivalent }
        #expect(titles == ["Voice Typing", "Sound File", "History", "Words", "Beta", "Conversation", "Meeting"])
        #expect(keys == ["1", "2", "3", "4", "5", "6"])
        let headings = view.items.map { $0.isSectionHeader }, areReady = lines.allSatisfy { !$0.isHidden && $0.keyEquivalentModifierMask == .command }
        #expect(headings == [false, false, false, false, true, false, false] && areReady)
        let withMini = lines.map { main.validateMenuItem($0) }
        #expect(!withMini.contains(true), "off with Mini")
        rig.app.switchView(to: .full)
        for (line, section) in zip(lines, FullSection.allCases) {
            let action = try #require(line.action)
            _ = main.perform(action, with: line)
            #expect(rig.app.section == section)
            let withFull = lines.map { main.validateMenuItem($0) }
            #expect(!withFull.contains(false))
            let marked = lines.filter { $0.state == .on }.map { $0.title }
            #expect(marked == [section.name])
        }
        rig.app.isChoosingFile = true
        let action = try #require(lines[0].action), isOn = main.validateMenuItem(lines[0])
        _ = main.perform(action, with: lines[0])
        #expect(!isOn && rig.app.section == .meeting, "the file panel goes first")
    }

    /// The keys of all menus, and the dictation shortcut, which macOS gives to the dictation first.
    @Test func noKeyIsThereTwice() throws {
        let main = make(), view = try menu("View", main), file = try fileMenu(main)
        let keys = (file.items + view.items).map { $0.keyEquivalent }.filter { !$0.isEmpty }
        #expect(keys.count == 12 && Set(keys).count == 12)
        #expect(rig.app.shortcut.modifiers == .option)
        let store = FakeStore()
        store.shortcut = Shortcut(keyCode: 20, keyLabel: "3", modifiers: .command)
        let app = Rig(store: store).app
        let other = MainMenu(canQuit: { true }, modes: ModeLink(current: { app.menuSection }, choose: { app.choose($0) }, shortcut: { app.shortcut })) {}
        let left = try menu("View", other).items.filter { !$0.isSectionHeader }.map { $0.keyEquivalent }
        #expect(left == ["1", "2", "", "4", "5", "6"])
    }

    @Test func theUserSeesOnlyFileWithQuitAndView() throws {
        let main = make(), file = try fileMenu(main)
        let parts = main.menu.items.map { $0.title }, seen = file.items.filter { !$0.isHidden }, titles = seen.map { $0.title }
        #expect(parts == ["Trusty Voice", "File", "View"])
        #expect(main.menu.items.first?.submenu?.items.isEmpty == true)
        #expect(titles == ["Quit Trusty Voice"])
        #expect(seen.first?.keyEquivalent == "q" && seen.first?.keyEquivalentModifierMask == .command)
    }

    @Test func theHiddenKeysGoOnWorking() throws {
        let hidden = try fileMenu(make()).items.filter { $0.isHidden }
        let keys = hidden.map { $0.keyEquivalent }, actions = hidden.map { $0.action }
        #expect(keys == ["w", "x", "c", "v", "a"])
        #expect(actions == [#selector(NSWindow.performClose(_:)), #selector(NSText.cut(_:)), #selector(NSText.copy(_:)),
                            #selector(NSText.paste(_:)), #selector(NSText.selectAll(_:))])
        for item in hidden {
            #expect(item.allowsKeyEquivalentWhenHidden && item.keyEquivalentModifierMask == .command)
            #expect(item.target == nil, "to whatever has the keyboard")
        }
    }

    /// Such as "Emoji & Symbols".
    @Test func anEntryThatMacOSAddsIsNotSeen() throws {
        let main = make()
        for menu in main.menu.items.compactMap({ $0.submenu }) {
            menu.addItem(withTitle: "Added", action: nil, keyEquivalent: "")
            main.menuNeedsUpdate(menu)
            #expect(menu.items.last?.isHidden == true)
        }
        let added = try menu("View", main).items.last
        #expect(added?.allowsKeyEquivalentWhenHidden == false, "such as the tab bar")
        let seen = try fileMenu(main).items.filter { !$0.isHidden }
        #expect(seen.count == 1)
    }

    @Test func quitAsksForKeptTextFirst() async throws {
        rig.mac.focused = nil
        await rig.record()
        await rig.optionW()
        let answers = Answers()
        let main = make { [rig] in answers.all.append(rig.app.prepareToQuit()) }
        let item = try #require(try fileMenu(main).items.first), action = try #require(item.action)
        #expect(main.validateMenuItem(item) == true)
        #expect(item.target === main)
        _ = main.perform(action)
        #expect(answers.all == [false] && rig.app.isBlockedByHeldText)
        #expect(rig.app.phase == .held("secret words", .noField))
        rig.app.dismiss()
        await rig.record()
        _ = main.perform(action)
        await rig.app.settle()
        #expect(answers.all == [false, false] && rig.app.phase == .recording && rig.microphone.isOpen, "a recording needs a yes")
    }

    @Test func quitIsOffWhenTheAppIsNotInFront() throws {
        let main = make(canQuit: false), answers = try fileMenu(main).items.map { main.validateMenuItem($0) }
        #expect(answers == [false, true, true, true, true, true])
    }
}
