import AppKit
import MeetingTester
import Observation
import SwiftUI
import VoiceMacCore

/// Why: with another app over the whole screen, Full is away and the menu bar with its red point is hidden. A meeting
/// must not be recorded without a sign.
/// What: a small panel with a red point, the time and Stop, while `needsMeetingPanel` says so. It never takes the
/// keyboard, is on every desktop and over apps that fill the screen, has no way to close it, and can be moved. Also the
/// item "Stop Meeting" for the menu of the robot.
/// Test: by hand on a Mac; the rule in `MeetingPanelTests`.
@MainActor final class MeetingPanel: NSObject {
    private final class Panel: NSPanel {
        override var canBecomeKey: Bool { false }
        override var canBecomeMain: Bool { false }
    }
    private final class Host: NSHostingView<MeetingSign> {
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    }

    private let app: DictationController
    private let meeting: MeetingTesterModel
    private var panel: Panel?
    /// Where the user left it, until the app ends.
    private var place: NSPoint?

    init(app: DictationController, meeting: MeetingTesterModel) {
        self.app = app
        self.meeting = meeting
        super.init()
        NotificationCenter.default.addObserver(self, selector: #selector(screensChanged),
                                               name: NSApplication.didChangeScreenParametersNotification, object: nil)
        follow()
    }

    /// Nil while no meeting runs.
    func menuItem() -> NSMenuItem? {
        guard meeting.isRunning else { return nil }
        let item = NSMenuItem(title: "Stop Meeting", action: #selector(stop), keyEquivalent: "")
        item.target = self
        return item
    }

    @objc private func stop() { meeting.stop() }

    /// A display that goes away can leave a shown panel outside every screen.
    @objc private func screensChanged() {
        if let panel { put(panel, at: panel.frame.origin) }
    }

    private func put(_ panel: NSPanel, at remembered: NSPoint?) {
        let main = NSScreen.screens.first { $0.frame.contains(NSEvent.mouseLocation) } ?? .main
        panel.setFrameOrigin(MeetingPanelPlace.origin(remembered: remembered, size: panel.frame.size,
                                                      screens: NSScreen.screens.map { $0.visibleFrame },
                                                      main: main?.visibleFrame ?? .zero))
    }

    private func follow() {
        withObservationTracking { update(isShown: app.needsMeetingPanel) } onChange: { [weak self] in
            Task { @MainActor in self?.follow() }
        }
    }

    private func update(isShown: Bool) {
        guard isShown else {
            place = panel?.frame.origin ?? place
            panel?.orderOut(nil)
            panel = nil
            return
        }
        guard panel == nil else { return }
        let host = Host(rootView: MeetingSign(meeting: meeting))
        let size = host.fittingSize
        let panel = Panel(contentRect: NSRect(origin: .zero, size: size), styleMask: [.borderless, .nonactivatingPanel],
                          backing: .buffered, defer: false)
        panel.contentView = host
        panel.isFloatingPanel = true
        panel.level = .statusBar
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        panel.hidesOnDeactivate = false
        // Hiding the app must not hide the sign.
        panel.canHide = false
        panel.isReleasedWhenClosed = false
        panel.isRestorable = false
        panel.isMovableByWindowBackground = true
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.title = "Trusty Voice meeting"
        put(panel, at: place)
        panel.orderFrontRegardless()
        self.panel = panel
    }
}

private struct MeetingSign: View {
    let meeting: MeetingTesterModel

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "record.circle.fill").foregroundStyle(.red).accessibilityLabel("Recording a meeting")
            Text(Duration.seconds(meeting.seconds.rounded(.down)).formatted(.time(pattern: .hourMinuteSecond)))
                .monospacedDigit()
            Button("Stop") { meeting.stop() }
        }
        .fixedSize()
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(.regularMaterial, in: Capsule())
    }
}
