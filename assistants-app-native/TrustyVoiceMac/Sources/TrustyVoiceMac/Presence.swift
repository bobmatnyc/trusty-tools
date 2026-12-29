import AppKit
import VoiceMacCore

/// Why: Full has a menu bar and a Dock icon, Mini has neither, and macOS gives them only to an ordinary app.
/// What: makes this app an ordinary one or an accessory; `isOrdinaryApp` decides. It never activates the app.
/// Test: physical, checks M7 to M10 of the checks page; the rule in `MenuBarTests`.
@MainActor final class Presence {
    private let app: DictationController

    init(app: DictationController) { self.app = app }

    /// Before a window takes the keyboard, and after it gave it back.
    func update() {
        let isOrdinary = NSApplication.shared.activationPolicy() == .regular
        let next = app.isOrdinaryApp(now: isOrdinary)
        if next != isOrdinary { NSApplication.shared.setActivationPolicy(next ? .regular : .accessory) }
    }
}
