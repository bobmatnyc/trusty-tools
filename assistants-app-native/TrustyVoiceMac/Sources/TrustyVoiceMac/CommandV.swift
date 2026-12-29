import Carbon.HIToolbox
import CoreGraphics
import VoiceMacCore

/// Why: Paste is the one way into native, browser and Electron fields alike.
/// What: one Command-V to whatever has the keyboard focus. Its flags are its own, so an Option key
/// that is still down does not change it.
/// Test: physical, checks 1 to 3 of the checks page; `FakeMac` stands in for it in tests.
@MainActor final class CommandV: PasteKey {
    func press() -> Bool {
        let source = CGEventSource(stateID: .privateState)
        let key = Self.keyCode(for: "v") ?? CGKeyCode(kVK_ANSI_V)
        guard let down = CGEvent(keyboardEventSource: source, virtualKey: key, keyDown: true),
              let up = CGEvent(keyboardEventSource: source, virtualKey: key, keyDown: false) else { return false }
        down.flags = .maskCommand
        up.flags = .maskCommand
        down.post(tap: .cgSessionEventTap)
        up.post(tap: .cgSessionEventTap)
        return true
    }

    /// The key that gives `character` with Command on the current layout, such as Dvorak.
    private static func keyCode(for character: String) -> CGKeyCode? {
        guard let source = TISCopyCurrentKeyboardLayoutInputSource()?.takeRetainedValue(),
              let property = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) else { return nil }
        let data = Unmanaged<CFData>.fromOpaque(property).takeUnretainedValue() as Data
        return data.withUnsafeBytes { bytes in
            guard let layout = bytes.bindMemory(to: UCKeyboardLayout.self).baseAddress else { return nil }
            return (0..<128).first { code in
                var dead: UInt32 = 0, length = 0
                var text = [UniChar](repeating: 0, count: 4)
                let status = UCKeyTranslate(layout, UInt16(code), UInt16(kUCKeyActionDown), UInt32(cmdKey >> 8),
                                            UInt32(LMGetKbdType()), OptionBits(kUCKeyTranslateNoDeadKeysMask),
                                            &dead, text.count, &length, &text)
                return status == noErr && String(utf16CodeUnits: text, count: length).lowercased() == character
            }.map { CGKeyCode($0) }
        }
    }
}
