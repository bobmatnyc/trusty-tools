import AppKit
import FileTranscript
import MeetingTester
import Observation
import SwiftUI
import VoiceMacCore

/// Why: Full is an ordinary window. It stays until the user closes it, and it must not take a dictation from its field.
/// What: it opens without the keyboard while a dictation runs, so the target field keeps it. When it closes, macOS gives
/// the keyboard back to the app before. A click into it makes it active; `TextInsertion` then keeps the text. It follows no
/// change of the app in front; it only tells when it is in the Dock, hidden or on another Space, and when it is back.
/// Test: by hand on a Mac; the rules in `ViewModeTests`.
@MainActor final class FullWindow: NSObject, NSWindowDelegate {
    private let app: DictationController
    private let file: FileTranscriptModel
    private let presence: Presence
    private let meeting: MeetingTesterModel
    /// Shows a running meeting while this window is not seen.
    let meetingPanel: MeetingPanel
    private let window: NSWindow
    private var lastRequest = 0
    /// As this class left it. The window itself also counts as not visible while the user hides the app.
    private var isOpen = false

    init(app: DictationController, file: FileTranscriptModel, beta: BetaTesters, presence: Presence, menu: NSMenu,
         openRecording: @escaping @MainActor () -> Void,
         openSettings: @escaping @MainActor (SystemPermissions.Page) -> Void) {
        self.app = app
        self.file = file
        self.presence = presence
        meeting = beta.meeting
        meetingPanel = MeetingPanel(app: app, meeting: beta.meeting)
        let content = NSHostingController(rootView: FullView(app: app, file: file, beta: beta, menu: menu, openRecording: openRecording,
                                                                openSettings: openSettings))
        content.sizingOptions = [.minSize]
        content.sceneBridgingOptions = [.toolbars]
        window = NSWindow(contentViewController: content)
        super.init()
        window.styleMask = [.titled, .closable, .miniaturizable, .resizable]
        window.title = "Trusty Voice"
        window.isReleasedWhenClosed = false
        // macOS must not save a picture of the texts for the next start.
        window.isRestorable = false
        window.delegate = self
        window.setContentSize(NSSize(width: 760, height: 620))
        window.center()
        window.setFrameAutosaveName("Full")
        // The user can open it beside an app that fills the screen; it does not fill the screen itself.
        window.collectionBehavior = [.fullScreenAuxiliary]
        for change in [NSApplication.didHideNotification, NSApplication.didUnhideNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(tellPlace), name: change, object: nil)
        }
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(tellPlace), name: NSWorkspace.activeSpaceDidChangeNotification, object: nil)
        follow()
    }

    private func follow() {
        withObservationTracking {
            // Read here, so that each change of them comes back to this place.
            let isVisible = app.isFullOpen, requests = app.fullRequests
            let isEditing = app.draft != nil
            // The menu bar must be there before the window takes the keyboard.
            if isVisible { presence.update() }
            update(isVisible: isVisible, isWanted: requests != lastRequest, isEditing: isEditing)
            lastRequest = requests
            // When Full has closed, the app before has the keyboard again.
            presence.update()
        } onChange: { [weak self] in
            Task { @MainActor in self?.follow() }
        }
    }

    private func update(isVisible: Bool, isWanted: Bool, isEditing: Bool) {
        guard isVisible else {
            if isOpen {
                isOpen = false
                let hadKeyboard = window.isKeyWindow
                window.orderOut(nil)
                // The shortcut editor goes on in the pane and needs the keyboard. Without the keyboard there is nothing to
                // give back, and to hide the app could close Spotlight or its own file panel.
                if hadKeyboard, !isEditing { NSApplication.shared.hide(nil) }
            }
            return
        }
        if isWanted || !isOpen { bringToFront() }
        isOpen = true
        if app.isEditedInFull, !window.isKeyWindow { takeKeyboard() }
    }

    /// While a dictation runs, the other app keeps the keyboard.
    private func bringToFront() {
        // This app may have hidden itself; a hidden app shows no window.
        NSApplication.shared.unhideWithoutActivation()
        if window.isMiniaturized { window.deminiaturize(nil) }
        switch app.phase {
        case .idle, .notice, .held: takeKeyboard()
        case .starting, .preparing, .recording, .transcribing, .inserting:
            // The user clicked the Dock icon, so this app has the keyboard already.
            if NSApplication.shared.isActive, NSApplication.shared.keyWindow == nil { return window.makeKeyAndOrderFront(nil) }
            // It comes to the Space that the user looks at.
            if !window.isOnActiveSpace { window.orderOut(nil) }
            window.orderFrontRegardless()
        }
    }

    private func takeKeyboard() {
        NSApplication.shared.activate()
        window.makeKeyAndOrderFront(nil)
    }

    /// Only the red button; a change to Mini does not come here. The transcript of a file ends with the window.
    func windowWillClose(_ notification: Notification) {
        file.close()
        isOpen = false
        app.closeView()
        NSApplication.shared.hide(nil)
    }

    /// Read from macOS each time, because a message can come late.
    @objc private func tellPlace() {
        app.fullIs(inDock: window.isMiniaturized, hidden: NSApplication.shared.isHidden, onThisSpace: window.isOnActiveSpace,
                   hasKeyboard: window.isKeyWindow, covered: !window.occlusionState.contains(.visible))
    }

    /// The picture in the Dock is made once and stays after the meeting, so it must not have its words.
    func windowWillMiniaturize(_ notification: Notification) {
        window.miniwindowImage = meeting.isRunning ? NSApplication.shared.applicationIconImage : nil
    }

    func windowDidMiniaturize(_ notification: Notification) { tellPlace() }
    func windowDidDeminiaturize(_ notification: Notification) { tellPlace() }
    /// Also when `bringToFront` moved it to this Space, for which macOS has no other message. So an older look cannot stay.
    func windowDidChangeOcclusionState(_ notification: Notification) { tellPlace() }
    func windowDidBecomeKey(_ notification: Notification) { tellPlace() }

    func windowDidResignKey(_ notification: Notification) {
        // After a change to Mini the editing goes on in the pane.
        if app.draft != nil, app.isFullVisible { app.cancelDraft() }
        tellPlace()
    }
}
