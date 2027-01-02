import AppKit
import VoiceMacCore

/// Why: the user presses the new shortcut in the pane or in Full, and the key must do nothing else there.
/// What: while the shortcut is edited, all keys for a window of this app end here, so none reaches a field or starts a
/// menu command.
/// Test: by hand on a Mac; the rules in `ShortcutEditingTests`.
@MainActor final class DraftKeys {
    private let app: DictationController
    private var monitor: Any?

    init(app: DictationController) {
        self.app = app
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp]) { [weak self] event in
            self?.take(event) == true ? nil : event
        }
    }

    private func take(_ event: NSEvent) -> Bool {
        // The quit question has its own keys.
        guard app.draft != nil, app.shownQuitQuestion == nil, event.window != nil else { return false }
        guard event.type == .keyDown, !event.isARepeat else { return true }
        let table: [(NSEvent.ModifierFlags, Shortcut.Modifiers)] = [
            (.control, .control), (.option, .option), (.shift, .shift), (.command, .command)]
        let modifiers = table.reduce(into: Shortcut.Modifiers()) {
            if event.modifierFlags.contains($1.0) { $0.insert($1.1) }
        }
        app.pressDraftKey(event.keyCode, label: Self.label(of: event), modifiers: modifiers)
        return true
    }

    private static let names: [UInt16: String] = [
        36: "Return", 48: "Tab", 49: "Space", 51: "Delete", 53: "Esc", 76: "Enter", 117: "Forward Delete",
        115: "Home", 119: "End", 116: "Page Up", 121: "Page Down", 123: "←", 124: "→", 125: "↓", 126: "↑",
        122: "F1", 120: "F2", 99: "F3", 118: "F4", 96: "F5", 97: "F6", 98: "F7", 100: "F8", 101: "F9",
        109: "F10", 103: "F11", 111: "F12", 105: "F13", 107: "F14", 113: "F15", 106: "F16", 64: "F17", 79: "F18", 80: "F19"
    ]

    private static func label(of event: NSEvent) -> String {
        if let name = names[event.keyCode] { return name }
        let text = event.characters(byApplyingModifiers: [])?.uppercased() ?? ""
        return text.isEmpty ? "Key \(event.keyCode)" : text
    }
}
