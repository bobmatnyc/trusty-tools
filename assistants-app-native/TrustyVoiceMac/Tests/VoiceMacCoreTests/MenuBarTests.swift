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
        MainMenu(canQuit: { canQuit }, quit: quit)
    }

    private func fileMenu(_ main: MainMenu) throws -> NSMenu { try #require(main.menu.items.last?.submenu) }

    @Test func theUserSeesOnlyFileWithQuit() throws {
        let main = make(), file = try fileMenu(main)
        let parts = main.menu.items.map { $0.title }, seen = file.items.filter { !$0.isHidden }, titles = seen.map { $0.title }
        #expect(parts == ["Trusty Voice", "File"])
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
