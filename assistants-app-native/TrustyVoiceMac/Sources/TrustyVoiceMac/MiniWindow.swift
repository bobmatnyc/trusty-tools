import AppKit
import Observation
import SwiftUI
import VoiceMacCore

/// Why: the face floats over the app that the user types in and must never take its keyboard.
/// What: a borderless panel that is never the key window and never activates this app. Outside the circle it is
/// transparent, and macOS gives clicks there to the window behind it. It keeps its place over a restart. A kept text comes into it
/// without a move, unless a part of the face is off the screen, and its buttons take no click in the first half second (`HeldControls`).
/// Test: by hand on a Mac; `FacePlaceTests`, `HeldFaceTests`.
@MainActor final class MiniWindow: NSObject, NSWindowDelegate {
    private final class Panel: NSPanel {
        override var canBecomeKey: Bool { false }
        override var canBecomeMain: Bool { false }
        var faceMenu: NSMenu?
        var takesClick: (NSEvent) -> Bool = { _ in true }
        private var isDropped = false

        /// The whole face has one menu, also over a button, so this comes before SwiftUI. Beside the circle the click is not ours.
        override func sendEvent(_ event: NSEvent) {
            let isForMenu = event.type == .rightMouseDown
                || (event.type == .leftMouseDown && event.modifierFlags.contains(.control))
            guard isForMenu, let faceMenu, let face = contentView, let outside = face.superview,
                  face.hitTest(outside.convert(event.locationInWindow, from: nil)) != nil else { return sendClick(event) }
            NSMenu.popUpContextMenu(faceMenu, with: event, for: face)
        }

        /// The whole click is dropped, not only its first half.
        private func sendClick(_ event: NSEvent) {
            if event.type == .leftMouseDown { isDropped = !takesClick(event) }
            switch event.type {
            case .leftMouseDown, .leftMouseDragged, .leftMouseUp: if isDropped { return }
            default: break
            }
            super.sendEvent(event)
        }
    }

    private final class Host: NSHostingView<MiniView> {
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
        var isOpen = false
        /// A corner does nothing, even if macOS sends its click here. The face stands on the lower edge of the window.
        override func hitTest(_ point: NSPoint) -> NSView? {
            let own = superview.map { convert(point, from: $0) } ?? point
            let fromBelow = isFlipped ? bounds.height - own.y : own.y
            let size = CGSize(width: FacePlace.diameter, height: FacePlace.diameter)
            let isOn = FacePlace.isOnFace(CGPoint(x: own.x, y: size.height - fromBelow), in: size, isOpen: isOpen)
            return isOn ? super.hitTest(point) : nil
        }
    }

    private static let place = "Mini"
    private let app: DictationController
    private let panel: Panel
    private let host: Host
    private var folding: Task<Void, Never>?
    private let held: HeldControls
    /// The last signal of a kept text that Mini has told.
    private var lastSignal = 0
    private var hasHeldText = false
    /// The pane stays beside the face.
    var moved: @MainActor () -> Void = {}
    /// What is seen of the face, also while the window still has to become smaller.
    var frame: NSRect? {
        guard panel.isVisible else { return nil }
        return host.isOpen ? panel.frame : FacePlace.window(isOpen: false, at: panel.frame, in: .zero)
    }

    init(app: DictationController, menu: NSMenu) {
        self.app = app
        let held = HeldControls(pause: { try? await Task.sleep(for: $0) })
        self.held = held
        panel = Panel(contentRect: FacePlace.window(isOpen: false, at: .zero, in: .zero), styleMask: [.borderless, .nonactivatingPanel],
                      backing: .buffered, defer: true)
        host = Host(rootView: MiniView(app: app, menu: menu, held: held))
        super.init()
        // The window has its size; the view must not change it.
        host.sizingOptions = []
        panel.contentView = host
        panel.faceMenu = menu
        panel.takesClick = { [weak self] event in self?.takes(event) ?? true }
        panel.isFloatingPanel = true
        panel.level = .statusBar
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        panel.hidesOnDeactivate = false
        // `FullWindow` hides this app to give the keyboard back; the face stays.
        panel.canHide = false
        panel.isReleasedWhenClosed = false
        panel.isRestorable = false
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.title = "Trusty Voice Mini"
        panel.delegate = self
        panel.setFrameUsingName(Self.place)
        panel.setFrame(FacePlace.window(isOpen: false, at: panel.frame, in: .zero), display: false)
        NotificationCenter.default.addObserver(self, selector: #selector(screensChanged),
                                               name: NSApplication.didChangeScreenParametersNotification, object: nil)
        follow()
    }

    private func follow() {
        withObservationTracking {
            update(isVisible: app.isMiniVisible, isOpen: app.isFaceOpen)
            showHeldText(app.heldPlace == .mini ? app.heldSignals : nil)
        } onChange: { [weak self] in
            Task { @MainActor in self?.follow() }
        }
    }

    private func update(isVisible: Bool, isOpen: Bool) {
        if isOpen != host.isOpen { fold(isOpen) }
        guard isVisible != panel.isVisible else { return moved() }
        if isVisible {
            bringOnScreen()
            if isOpen { open() }
            panel.orderFrontRegardless()
            // The shape is known only after the first drawing.
            Task { @MainActor [weak self] in self?.panel.invalidateShadow() }
        } else {
            panel.orderOut(nil)
        }
        moved()
    }

    /// `signal`: nil without a kept text here. Each new one is told once and starts the wait of the buttons.
    private func showHeldText(_ signal: Int?) {
        guard let signal else {
            if hasHeldText { held.gone() }
            hasHeldText = false
            return
        }
        let isNew = !hasHeldText, isSignal = signal != lastSignal
        guard isNew || isSignal else { return }
        hasHeldText = true
        lastSignal = signal
        // The user may have dragged the open face over an edge, and all buttons must be seen.
        open()
        held.came(signal, at: ProcessInfo.processInfo.systemUptime)
        guard isSignal else { return }
        if let words = app.heldAnnouncement { AccessibilityNotification.Announcement(words).post() }
        // A refused start or quit.
        guard !isNew, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else { return }
        panel.alphaValue = 0.4
        NSAnimationContext.runAnimationGroup { context in
            context.duration = 0.25
            panel.animator().alphaValue = 1
        }
    }

    /// Only the places of the three buttons wait; Stop, the small buttons and a drag work at once.
    private func takes(_ event: NSEvent) -> Bool {
        guard app.heldPlace == .mini else { return true }
        let point = CGPoint(x: event.locationInWindow.x - FacePlace.diameter / 2, y: FacePlace.diameter / 2 - event.locationInWindow.y)
        return !FaceLayout.isOnHeldButton(point, hasInsert: app.canInsertHeldText) || held.takes(clickAt: event.timestamp, app.heldSignals)
    }

    /// The display of Mini can go away, and a kept text is only there.
    @objc private func screensChanged() {
        guard panel.isVisible else { return }
        let old = panel.frame
        bringOnScreen()
        if host.isOpen { open() }
        if hasHeldText, panel.frame != old { held.came(lastSignal, at: ProcessInfo.processInfo.systemUptime) }
    }

    /// The window has room for the whole circle before the circle grows, and gets smaller after it is folded. A new start in
    /// between ends the folding.
    private func fold(_ isOpen: Bool) {
        host.isOpen = isOpen
        folding?.cancel()
        if isOpen { open() }
        folding = Task { @MainActor [weak self] in
            // A little longer than the animation of `MiniView`.
            try? await Task.sleep(for: .milliseconds(Int(MiniView.foldSeconds * 1_000) + 80))
            guard !Task.isCancelled, let self else { return }
            if !isOpen { panel.setFrame(FacePlace.window(isOpen: false, at: panel.frame, in: .zero), display: true) }
            panel.invalidateShadow()
        }
    }

    /// Above the pane.
    func raise() { if panel.isVisible { panel.orderFrontRegardless() } }

    private func open() {
        let screens = NSScreen.screens.map { (whole: $0.frame, free: $0.visibleFrame) }
        guard let frame = FacePlace.open(at: panel.frame, screens: screens, main: NSScreen.main?.visibleFrame) else { return }
        panel.setFrame(frame, display: true)
    }

    /// The first time, or when the display of the last place is gone: low on the screen with the pointer.
    private func bringOnScreen() {
        let isSaved = UserDefaults.standard.string(forKey: "NSWindow Frame \(Self.place)") != nil
        guard !isSaved || !NSScreen.screens.contains(where: { $0.visibleFrame.intersects(panel.frame) }),
              let screen = NSScreen.screens.first(where: { $0.frame.contains(NSEvent.mouseLocation) }) ?? .main else { return }
        panel.setFrameOrigin(NSPoint(x: screen.visibleFrame.midX - panel.frame.width / 2, y: screen.visibleFrame.minY + 80))
    }

    func windowDidMove(_ notification: Notification) {
        panel.saveFrame(usingName: Self.place)
        moved()
    }
}
