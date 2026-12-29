import AppKit
import Observation
import SwiftUI
import VoiceMacCore

/// Why: the target field must keep the keyboard while the pane is on the screen.
/// What: the words and lists beside the round face, in a floating panel that never activates the app. It takes the
/// keyboard only while the shortcut is edited, and gives it back afterwards.
/// Test: physical, checks 4 and M2 of the checks page; its place in `FacePlaceTests`.
@MainActor final class Pane: NSObject, NSWindowDelegate {
    private final class Panel: NSPanel {
        var takesKeys = false
        override var canBecomeKey: Bool { takesKeys }
        override var canBecomeMain: Bool { false }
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
        face.moved = { [weak self] in self?.resize() }
        follow()
    }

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
             app.model, app.isPreparing, app.download?.engine, app.engineProblem)
        guard app.isDetailVisible else {
            panel.takesKeys = false
            panel.orderOut(nil)
            goal = nil
            slideEnd = .distantPast
            return
        }
        let isNew = !panel.isVisible
        if panel.takesKeys, !isEditing {
            // Only a panel that leaves the screen gives the keyboard back to the app in front.
            panel.takesKeys = false
            panel.orderOut(nil)
            // Only after an edit that began in Full.
            if NSApplication.shared.isActive { NSApplication.shared.hide(nil) }
        }
        resize()
        // Kept text and messages are there at once; only a panel that a button opened slides.
        let slides = isNew && app.panelButton != nil && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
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
        // SwiftUI lays out the new state after this turn.
        Task { @MainActor [weak self] in self?.resize() }
    }

    /// Beside the face, and never over it.
    private func resize() {
        guard let face = face.frame, let screen = NSScreen.screens.first(where: { $0.frame.intersects(face) }) ?? .main else { return }
        host.layoutSubtreeIfNeeded()
        let button = app.panelButton.map { face.midX + FaceLayout.small($0.rawValue).midX }
        // Kept text and messages stay below, as they were.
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
