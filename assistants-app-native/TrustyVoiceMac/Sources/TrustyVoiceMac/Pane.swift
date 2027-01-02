import AppKit
import Observation
import SwiftUI
import VoiceMacCore

extension DictationController {
    /// The Copy button of a kept text, in Mini, in Full and in the notice. VoiceOver says what each click did.
    func copyHeldTextAndTell() {
        if let words = copyHeldText() { AccessibilityNotification.Announcement(words).post() }
    }
}

/// Why: the target field must keep the keyboard while the pane is on the screen.
/// What: the words and lists beside the round face, in a floating panel that never activates the app. It takes the
/// keyboard only while the shortcut is edited, and gives it back afterwards. For a kept text while Full is
/// open and another app is in front it is the notice, on the screen that the user works on.
/// Test: by hand on a Mac; its place in `FacePlaceTests`.
@MainActor final class Pane: NSObject, NSWindowDelegate {
    private final class Panel: NSPanel {
        var takesKeys = false
        override var canBecomeKey: Bool { takesKeys }
        override var canBecomeMain: Bool { false }
        var clickCounts: (NSEvent) -> Bool = { _ in true }
        private var isDropped = false

        /// The whole click is dropped, not only its first half, for every button of the notice.
        override func sendEvent(_ event: NSEvent) {
            if event.type == .leftMouseDown { isDropped = !clickCounts(event) }
            switch event.type {
            case .leftMouseDown, .leftMouseDragged, .leftMouseUp: if isDropped { return }
            default: break
            }
            super.sendEvent(event)
        }
    }

    /// The first click must work although the pane is never the active window.
    private final class Host: NSHostingView<PaneView> {
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    }

    private let app: DictationController
    private let panel: Panel
    private let host: Host
    private let face: MiniWindow
    /// Where the pane belongs, and until when it is on its way there.
    private var goal: NSRect?
    private var slideEnd = Date.distantPast
    private static let slideSeconds = 0.25
    /// The screen of the notice, and the last signal that was shown.
    private var noticeScreen: NSScreen?
    private var lastSignal = 0
    private var watch: Task<Void, Never>?
    private var clicks = NoticeClicks()

    init(app: DictationController, face: MiniWindow, openRecording: @escaping @MainActor () -> Void,
         openSettings: @escaping @MainActor (SystemPermissions.Page) -> Void) {
        self.app = app
        self.face = face
        host = Host(rootView: PaneView(app: app, openRecording: openRecording, openSettings: openSettings))
        panel = Panel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: true)
        super.init()
        panel.contentView = host
        panel.isFloatingPanel = true
        panel.level = .statusBar
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        panel.hidesOnDeactivate = false
        panel.canHide = false
        panel.isReleasedWhenClosed = false
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.delegate = self
        panel.clickCounts = { [weak self] event in
            guard let self, self.app.needsHeldNotice else { return true }
            return clicks.counts(at: event.timestamp)
        }
        face.moved = { [weak self] in self?.resize() }
        NotificationCenter.default.addObserver(self, selector: #selector(screensChanged),
                                               name: NSApplication.didChangeScreenParametersNotification, object: nil)
        follow()
    }

    /// The display of the notice can go away.
    @objc private func screensChanged() { if app.needsHeldNotice { resize() } }

    /// Runs `update` now and after each change of the state it reads.
    private func follow() {
        withObservationTracking { update() } onChange: { [weak self] in
            Task { @MainActor in self?.follow() }
        }
    }

    private func update() {
        let isEditing = app.draft != nil
        // Read so that a change of the content also changes the size.
        _ = (app.phase, app.draftProblem, app.isBlockedByHeldText, app.isShortcutRefused, app.showsClashNote,
             app.isAccessibilityMissing, app.isHistoryOpen, app.isPaneOpen, app.history.entries.count, app.engine,
             app.model, app.isPreparing, app.download?.engine, app.engineProblem, app.isHeldTextHidden, app.heldSignals, app.heldCopy,
             app.hasEarlierText, app.quitLine, app.showsUpdateNotice)
        watchForPasswordFields()
        guard app.isDetailVisible || app.needsHeldNotice else {
            panel.takesKeys = false
            panel.orderOut(nil)
            goal = nil
            slideEnd = .distantPast
            return
        }
        let isNew = !panel.isVisible, isSignal = app.needsHeldNotice && app.heldSignals != lastSignal
        // The screen with the keyboard focus, also of another app.
        if isSignal || isNew { noticeScreen = .main }
        if isSignal {
            lastSignal = app.heldSignals
            // Another text can come at the same place and in the same size.
            clicks.moved(at: ProcessInfo.processInfo.systemUptime)
        }
        if panel.takesKeys, !isEditing {
            // Only a panel that leaves the screen gives the keyboard back to the app in front.
            panel.takesKeys = false
            panel.orderOut(nil)
            // Only after an edit that began in Full.
            if NSApplication.shared.isActive { NSApplication.shared.hide(nil) }
        }
        resize()
        // Kept text and messages are there at once; only a panel that a button opened slides.
        let slides = isNew && app.panelButton != nil && !app.needsHeldNotice
            && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        if slides { goToSlideStart() } else if isNew { panel.alphaValue = 1 }
        if isEditing, !panel.takesKeys {
            panel.takesKeys = true
            panel.makeKeyAndOrderFront(nil)
        } else {
            panel.orderFrontRegardless()
        }
        // It comes out from behind the face.
        face.raise()
        if slides { slide() }
        if isSignal { signal(isNew: isNew) }
        // SwiftUI lays out the new state after this turn.
        Task { @MainActor [weak self] in self?.resize() }
    }

    /// While a kept text can be read over another app, here or in Mini: at once, and then twice a second.
    private func watchForPasswordFields() {
        guard app.needsHeldNotice || app.heldPlace == .mini, !app.isHeldTextHidden else {
            watch?.cancel()
            watch = nil
            return
        }
        guard watch == nil else { return }
        lookForPasswordField()
        watch = Task { [weak self] in
            while true {
                try? await Task.sleep(for: .milliseconds(500))
                guard !Task.isCancelled, let self else { return }
                lookForPasswordField()
            }
        }
    }

    private func lookForPasswordField() {
        let session = CGSessionCopyCurrentDictionary() as? [String: Any]
        if session?["CGSSessionScreenIsLocked"] as? Bool != true { app.lookForPasswordField() }
    }

    /// The user pressed the key again and nothing starts, so the notice shows once more. It says so to VoiceOver too.
    private func signal(isNew: Bool) {
        if let words = app.heldAnnouncement { AccessibilityNotification.Announcement(words).post() }
        guard !isNew, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else { return }
        panel.alphaValue = 0.2
        NSAnimationContext.runAnimationGroup { context in
            context.duration = Self.slideSeconds
            panel.animator().alphaValue = 1
        }
    }

    private func resizeNotice() {
        let screen = noticeScreen.flatMap { NSScreen.screens.contains($0) ? $0 : nil } ?? .main
        guard let screen else { return }
        host.layoutSubtreeIfNeeded()
        let frame = FacePlace.notice(host.fittingSize, in: screen.visibleFrame)
        guard frame != goal else { return }
        goal = frame
        slideEnd = .distantPast
        panel.alphaValue = 1
        panel.setFrame(frame, display: true)
        panel.invalidateShadow()
        clicks.moved(at: ProcessInfo.processInfo.systemUptime)
    }

    /// Beside the face, and never over it.
    private func resize() {
        if app.needsHeldNotice { return resizeNotice() }
        guard let face = face.frame, let screen = NSScreen.screens.first(where: { $0.frame.intersects(face) }) ?? .main else { return }
        host.layoutSubtreeIfNeeded()
        let button = app.panelButton.map { face.midX + FaceLayout.small($0.rawValue).midX }
        // Messages stay below, as they were.
        let frame = FacePlace.pane(host.fittingSize, at: face, in: screen.visibleFrame, button: button,
                                   isAbove: button != nil && app.phase == .idle)
        guard frame != goal else { return }
        goal = frame
        if slideEnd > .now { return slide() }
        // It may have been hidden in the middle of a slide.
        panel.alphaValue = 1
        panel.setFrame(frame, display: true)
        panel.invalidateShadow()
    }

    private func goToSlideStart() {
        guard let goal, let face = face.frame else { return }
        panel.alphaValue = 0
        panel.setFrame(FacePlace.slideStart(goal, at: face), display: true)
    }

    /// From where it is now, so a new goal in between only turns it. The buttons of the pane work all the time.
    private func slide() {
        guard let goal else { return }
        slideEnd = .now + Self.slideSeconds
        NSAnimationContext.runAnimationGroup { context in
            context.duration = Self.slideSeconds
            context.timingFunction = CAMediaTimingFunction(name: .easeOut)
            panel.animator().setFrame(goal, display: true)
            panel.animator().alphaValue = 1
        }
        // The end is certain, also when macOS dropped a part of the animation.
        Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(Self.slideSeconds + 0.05))
            guard let self, self.slideEnd <= .now, let goal = self.goal else { return }
            panel.alphaValue = 1
            if panel.frame != goal { panel.setFrame(goal, display: true) }
            panel.invalidateShadow()
        }
    }

    /// A click into another app ends the editing; the keys belong to that app again.
    func windowDidResignKey(_ notification: Notification) {
        // After a change to Full the editing goes on there.
        if app.draft != nil, app.isDetailVisible { app.cancelDraft() }
    }
}
