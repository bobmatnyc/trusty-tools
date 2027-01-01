import AppKit
import ScriptGate
import VoiceMacCore

/// Why: dictation belongs to no window, so with Mini the app is only an item in the menu bar.
/// What: connects the real system parts to `DictationController`, and makes the windows for its two views.
/// Test: by hand on a Mac.
@main @MainActor final class TrustyVoiceMacApp: NSObject, NSApplicationDelegate, NSMenuDelegate {
    private let permissions = SystemPermissions()
    private var app: DictationController?
    private var mini: MiniWindow?
    private var focusWatcher: FocusWatcher?
    private var pane: Pane?
    private var full: FullWindow?
    private var beta: BetaTesters?
    private var draftKeys: DraftKeys?
    private var recording: RecordingFile?
    private var status: NSStatusItem?
    private var mainMenu: MainMenu?
    private var questionKeys = QuitQuestionKeys()
    private var isCheckingForUpdates = false
    private var updateAnswer: UpdateAnswer?
    private let updates: UpdateWatch

    private init(updates: UpdateWatch) {
        self.updates = updates
        super.init()
    }

    static func main() {
        let updates = UpdateWatch(check: { await BuildSignature.check() }, pause: { try? await Task.sleep(for: $0) })
        let delegate = TrustyVoiceMacApp(updates: updates)
        NSApplication.shared.delegate = delegate
        NSApplication.shared.setActivationPolicy(.accessory)
        // `run` keeps this frame, and so the delegate, until the app ends.
        withExtendedLifetime(delegate) { NSApplication.shared.run() }
    }

    func applicationWillFinishLaunching(_ notification: Notification) { EventGate.close() }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let log = SystemLog()
        if !EventGate.close() { log.note(.scriptDictionaryMissing) }
        guard waitForOtherCopy() else { return NSApplication.shared.terminate(nil) }
        let engines = Engines(log: log)
        let app = DictationController(.init(
            hotKeys: HotKeyCenter(), permissions: permissions, focus: AccessibilityFocus(),
            clipboard: PasteboardClipboard(.general), pasteKey: CommandV(), microphone: MicrophoneCapture(),
            transcriber: { engines[$0] }, store: DefaultsStore(.standard),
            vocabulary: VocabularyFile(.applicationSupportDirectory.appending(path: "io.trusty.voice.mac/Words.json")), log: log,
            pause: { try? await Task.sleep(for: $0) }))
        self.app = app
        // Before Full, which can open at once and then shows it.
        // A question over the page takes its keys first.
        let modes = ModeLink(current: { NSApplication.shared.keyWindow?.sheetParent == nil ? app.menuSection : nil },
                             choose: { app.choose($0) }, shortcut: { app.shortcut })
        let mainMenu = MainMenu(canQuit: { app.needsMenuBar && NSApplication.shared.isActive }, modes: modes) {
            NSApplication.shared.terminate(nil)
        }
        self.mainMenu = mainMenu
        NSApplication.shared.mainMenu = mainMenu.menu
        // Without a Help menu macOS puts its search field into another one, unless there is one outside the menu bar.
        NSApplication.shared.helpMenu = NSMenu()
        // One menu for the robot, Mini and Full. It is made new each time it opens.
        let menu = NSMenu()
        menu.delegate = self
        menu.autoenablesItems = false
        menu.allowsContextMenuPlugIns = false
        let presence = Presence(app: app), recording = RecordingFile(app: app, presence: presence), mini = MiniWindow(app: app, menu: menu)
        self.recording = recording
        self.mini = mini
        focusWatcher = FocusWatcher(app: app)
        draftKeys = DraftKeys(app: app)
        pane = Pane(app: app, face: mini, openRecording: { recording.choose() }) { [permissions] in permissions.openSettings($0) }
        let beta = BetaTesters(app: app, live: engines.live)
        self.beta = beta
        full = FullWindow(app: app, file: recording.model, beta: beta, presence: presence, menu: menu,
                          openRecording: { recording.choose() }) { [permissions] in
            permissions.openSettings($0)
        }
        let status = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        status.button?.image = Self.menuMark()
        status.menu = menu
        self.status = status
        followSign()
        watchSession()
        Task { [weak self] in
            while let app = self?.app {
                app.refreshPermissions()
                app.offerUpdateNotice()
                try? await Task.sleep(for: .seconds(1))
            }
        }
        app.openUpdateDetails = { [weak self] in self?.checkForUpdates() }
        Task { [weak self] in
            while let self {
                self.app?.learn(await updates.look())
                try? await Task.sleep(for: .seconds(3_600))
            }
        }
    }

    /// The robot of the app icon in one colour; macOS colours it for a light or dark menu bar. `followSign` puts a
    /// mark beside it. Without the picture, as under `swift run`, the menu must still be there.
    private static func menuMark() -> NSImage? {
        guard let mark = Bundle.main.image(forResource: "MenuMark") else {
            return NSImage(systemSymbolName: "waveform", accessibilityDescription: "Trusty Voice")
        }
        mark.isTemplate = true
        mark.accessibilityDescription = "Trusty Voice"
        return mark
    }

    /// Full can be covered, so a red point beside the robot shows its recording, and an orange one kept text or a message.
    private func followSign() {
        withObservationTracking {
            guard let app, let status, let button = status.button else { return }
            let colour: NSColor?, words: String
            switch app.menuSign {
            case .none: (colour, words) = (nil, "Trusty Voice")
            case .recording: (colour, words) = (.systemRed, "Trusty Voice, recording")
            case .message: (colour, words) = (.systemOrange, "Trusty Voice, kept text or a message")
            }
            status.length = colour == nil ? NSStatusItem.squareLength : NSStatusItem.variableLength
            button.imagePosition = colour == nil ? .imageOnly : .imageLeading
            button.attributedTitle = NSAttributedString(
                string: colour == nil ? "" : "●", attributes: [.foregroundColor: colour ?? .labelColor, .font: NSFont.systemFont(ofSize: 14)])
            button.toolTip = words
            button.setAccessibilityLabel(words)
        } onChange: { [weak self] in
            Task { @MainActor in self?.followSign() }
        }
    }

    /// The Dock icon, also while a dictation runs. Without Full there is nothing to bring back.
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        app?.bringFullBack() != true
    }

    /// Another build has the same bundle identifier, so macOS lets both run. Until it is gone, this one
    /// has no shortcut, no microphone and no menu. False when the user quits this one instead.
    private func waitForOtherCopy() -> Bool {
        while let identifier = Bundle.main.bundleIdentifier,
              NSRunningApplication.runningApplications(withBundleIdentifier: identifier)
                .contains(where: { $0 != .current && !$0.isTerminated }) {
            let alert = NSAlert()
            alert.messageText = "Another Trusty Voice is still running."
            alert.informativeText = "Click its icon in the menu bar, a robot or a waveform, and choose Quit Trusty Voice. "
                + "Then click Continue. This is version \(Self.version)."
            alert.addButton(withTitle: "Continue")
            alert.addButton(withTitle: "Quit This One")
            NSApplication.shared.activate()
            if alert.runModal() == .alertSecondButtonReturn { return false }
        }
        return true
    }

    private static let version = AppVersion.running.line

    /// Fast user switching ends the session; the screen lock does not, and only a distributed
    /// notification of macOS, which Apple does not document, tells about it. A dark screen is the
    /// documented sign that usually comes with a lock.
    private func watchSession() {
        let workspace = NSWorkspace.shared.notificationCenter
        workspace.addObserver(self, selector: #selector(interrupt), name: NSWorkspace.willSleepNotification, object: nil)
        workspace.addObserver(self, selector: #selector(interrupt), name: NSWorkspace.screensDidSleepNotification, object: nil)
        workspace.addObserver(self, selector: #selector(interrupt),
                              name: NSWorkspace.sessionDidResignActiveNotification, object: nil)
        DistributedNotificationCenter.default().addObserver(
            self, selector: #selector(interrupt), name: .init("com.apple.screenIsLocked"), object: nil,
            suspensionBehavior: .deliverImmediately)
    }

    /// Every way to quit comes here. Held text is not lost by quitting: the pane asks for Copy or Discard first. A recording
    /// is not cut off without a question.
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard let app else { return .terminateNow }
        guard app.shownQuitQuestion == nil else {
            showQuestion()
            return .terminateCancel
        }
        // A yes counts only for its own question; other work that is there by then gets one of its own.
        var confirmed: QuitQuestion?
        while let question = app.quitQuestion, question != confirmed {
            guard wantsQuit(question, app) else { return .terminateCancel }
            confirmed = question
        }
        // While the question was there, the dictation may have become a kept text.
        guard app.prepareToQuit(confirmed: confirmed) else {
            // Full can be covered, and its question must be seen.
            app.bringFullBack()
            return .terminateCancel
        }
        recording?.model.quit()
        // The controller has asked the conversation to end. The gateway should still hear of it.
        guard let conversation = beta?.conversation, conversation.isRunning else { return .terminateNow }
        Task {
            await conversation.waitUntilFinished()
            sender.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }

    /// The recording goes on meanwhile.
    private func wantsQuit(_ question: QuitQuestion, _ app: DictationController) -> Bool {
        app.shownQuitQuestion = question
        defer { app.shownQuitQuestion = nil }
        let alert = NSAlert()
        alert.messageText = question.title
        alert.informativeText = question.line
        let keep = alert.addButton(withTitle: question.keep)
        alert.addButton(withTitle: "Quit")
        questionKeys = QuitQuestionKeys()
        let monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp]) { [weak self] event in
            guard let self else { return event }
            let isDown = event.type == .keyDown
            switch questionKeys.take(event.keyCode, isDown: isDown, isRepeat: isDown && event.isARepeat) {
            case .other: return event
            case .taken: return nil
            case .keep:
                keep.performClick(nil)
                // The alert looks at its answer only after another event.
                if let next = NSEvent.otherEvent(with: .applicationDefined, location: .zero, modifierFlags: [], timestamp: 0,
                                                 windowNumber: 0, context: nil, subtype: 0, data1: 0, data2: 0) {
                    NSApplication.shared.postEvent(next, atStart: false)
                }
                return nil
            }
        }
        defer { if let monitor { NSEvent.removeMonitor(monitor) } }
        return showInFront(alert) == .alertSecondButtonReturn
    }

    /// The question can be behind the windows of another app.
    @objc private func showQuestion() { NSApplication.shared.activate() }

    /// The app in front gets the keyboard back afterwards, so that a dictated text can still go in.
    private func showInFront(_ alert: NSAlert) -> NSApplication.ModalResponse {
        let front = NSWorkspace.shared.frontmostApplication
        NSApplication.shared.activate()
        let answer = alert.runModal()
        if let front, front != .current {
            NSApplication.shared.yieldActivation(to: front)
            front.activate(from: .current)
        }
        return answer
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        guard let app else { return }
        app.refreshPermissions()
        menu.removeAllItems()
        // Nothing here may change what the question is about.
        guard app.shownQuitQuestion == nil else {
            return add(to: menu, "Quit Trusty Voice? Show the Question", #selector(showQuestion))
        }
        if app.menuSign == .message {
            if case .held = app.phase {
                add(to: menu, "Text Was Kept. Show It", #selector(showPane))
            } else {
                add(to: menu, "There Is a Message. Show It", #selector(showPane))
            }
            menu.addItem(.separator())
        }
        let isRecording = app.phase == .recording
        add(to: menu, "\(isRecording ? "Stop" : "Start") Dictation (\(app.shortcut.symbols))", #selector(toggle),
            enabled: app.draft == nil && app.desk.holder == nil)
        if let item = full?.meetingPanel.menuItem() { menu.addItem(item) }
        add(to: menu, "Show Trusty Voice", #selector(showPane))
        add(to: menu, app.isFullVisible ? "Switch to Mini" : "Switch to Full", #selector(switchView))
        add(to: menu, "Past Transcriptions", #selector(showHistory))
        add(to: menu, "Copy Last Text", #selector(copyLast), enabled: app.lastText != nil)
        add(to: menu, "Open a recording…", #selector(openRecording))
        add(to: menu, app.words.menuTitle, #selector(showWords))
        menu.addItem(engineItem(app))
        menu.addItem(.separator())
        if permissions.microphone == .denied { add(to: menu, "Microphone Is Off. Open Settings", #selector(openMicrophone)) }
        if app.isAccessibilityMissing { add(to: menu, "Accessibility Is Off. Open Settings", #selector(openAccessibility)) }
        add(to: menu, "Credits and Licenses", #selector(showCredits))
        add(to: menu, "Version \(Self.version)", nil, enabled: false)
        if let build = app.readyBuild {
            add(to: menu, "Build \(build.number) Is Ready. Show Where", #selector(checkForUpdates),
                enabled: !isCheckingForUpdates && app.canCheckForUpdates)
        }
        add(to: menu, isCheckingForUpdates ? "Checking for Updates…" : "Check for Updates", #selector(checkForUpdates),
            enabled: !isCheckingForUpdates && app.canCheckForUpdates)
        add(to: menu, "Quit Trusty Voice", #selector(quit))
    }

    /// The way to the engine that needs no pane.
    private func engineItem(_ app: DictationController) -> NSMenuItem {
        let choices = NSMenu()
        choices.autoenablesItems = false
        for engine in EngineID.allCases {
            add(to: choices, engine.name, #selector(chooseEngine(_:)), enabled: app.canChooseEngine)
            choices.items.last?.representedObject = engine.rawValue
            choices.items.last?.state = engine == app.engine ? .on : .off
        }
        if let reason = app.engineLockLine { add(to: choices, reason, nil, enabled: false) }
        let item = NSMenuItem(title: "Engine: \(app.engine.name)", action: nil, keyEquivalent: "")
        item.submenu = choices
        return item
    }

    @objc private func chooseEngine(_ item: NSMenuItem) {
        if let engine = (item.representedObject as? String).flatMap(EngineID.init) { app?.chooseEngine(engine) }
    }

    private func add(to menu: NSMenu, _ title: String, _ action: Selector?, enabled: Bool = true) {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: "")
        item.target = self
        item.isEnabled = enabled
        menu.addItem(item)
    }

    @objc private func interrupt() { app?.interrupt() }
    @objc private func toggle() { app?.toggle() }
    @objc private func showPane() { app?.openPane() }
    @objc private func switchView() { app?.switchView() }
    @objc private func showHistory() { app?.openHistory() }
    @objc private func showWords() { app?.show(.words) }
    @objc private func copyLast() { app?.copyLastText() }
    @objc private func openRecording() { recording?.choose() }
    @objc private func openMicrophone() { permissions.openSettings(.microphone) }
    @objc private func openAccessibility() { permissions.openSettings(.accessibility) }
    /// Opens a text file in the user's text editor.
    @objc private func showCredits() {
        if let file = Bundle.main.url(forResource: "Credits", withExtension: "txt") { NSWorkspace.shared.open(file) }
    }
    /// Also for the line and the notice of a ready build, so its signature is checked again. The answer opens from the run
    /// loop: a window that waits for a click inside a task would hold all others.
    @objc private func checkForUpdates() {
        guard !isCheckingForUpdates else { return }
        isCheckingForUpdates = true
        Task {
            let answer = await updates.look()
            app?.learn(answer, isAsked: true)
            updateAnswer = answer
            isCheckingForUpdates = false
            perform(#selector(showUpdateAnswer), with: nil, afterDelay: 0)
        }
    }

    @objc private func showUpdateAnswer() {
        // A dictation that began meanwhile goes first; the user can check again.
        guard let answer = updateAnswer, app?.canCheckForUpdates == true else { return }
        updateAnswer = nil
        let alert = NSAlert()
        alert.messageText = answer.title
        alert.informativeText = answer.line + " This is version \(Self.version)."
        _ = showInFront(alert)
    }

    @objc private func quit() { NSApplication.shared.terminate(nil) }
}
