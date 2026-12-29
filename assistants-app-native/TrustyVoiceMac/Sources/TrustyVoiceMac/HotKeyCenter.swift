import Carbon.HIToolbox
import VoiceMacCore

/// Why: a shortcut must work in every app, without the Accessibility permission.
/// What: Carbon hot keys, registered as exclusive. Measured on macOS 26.6: macOS refuses a key only
/// when both apps ask for it exclusively (-9878); every other double registration succeeds and
/// nobody is told. The CarbonEvents.h header says that an exclusive key goes to its owner only.
/// Test: physical, checks 1 and 9 of the checks page; `FakeHotKeys` stands in for it in tests.
@MainActor final class HotKeyCenter: HotKeys {
    private var registered: [HotKeyID: EventHotKeyRef] = [:]
    private var actions: [HotKeyID: @MainActor () -> Void] = [:]
    private var handler: EventHandlerRef?
    private static let signature: OSType = 0x5456_4D43 // "TVMC"

    func register(_ id: HotKeyID, keyCode: UInt16, modifiers: Shortcut.Modifiers,
                  action: @escaping @MainActor () -> Void) -> Bool {
        unregister(id)
        guard installHandler() else { return false }
        var reference: EventHotKeyRef?
        let status = RegisterEventHotKey(UInt32(keyCode), Self.carbon(modifiers),
                                         EventHotKeyID(signature: Self.signature, id: id.rawValue),
                                         GetApplicationEventTarget(), OptionBits(kEventHotKeyExclusive), &reference)
        guard status == noErr, let reference else { return false }
        registered[id] = reference
        actions[id] = action
        return true
    }

    func unregister(_ id: HotKeyID) {
        if let reference = registered.removeValue(forKey: id) { UnregisterEventHotKey(reference) }
        actions[id] = nil
    }

    private static func carbon(_ modifiers: Shortcut.Modifiers) -> UInt32 {
        let table: [(Shortcut.Modifiers, Int)] = [(.control, controlKey), (.option, optionKey),
                                                  (.shift, shiftKey), (.command, cmdKey)]
        return table.reduce(0) { modifiers.contains($1.0) ? $0 | UInt32($1.1) : $0 }
    }

    /// The center lives as long as the app, so the handler is never removed.
    private func installHandler() -> Bool {
        guard handler == nil else { return true }
        var type = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let context = Unmanaged.passUnretained(self).toOpaque()
        return InstallEventHandler(GetApplicationEventTarget(), { _, event, context in
            var key = EventHotKeyID()
            guard let context, GetEventParameter(event, EventParamName(kEventParamDirectObject),
                                                 EventParamType(typeEventHotKeyID), nil,
                                                 MemoryLayout<EventHotKeyID>.size, nil, &key) == noErr,
                  let id = HotKeyID(rawValue: key.id) else { return OSStatus(eventNotHandledErr) }
            let address = UInt(bitPattern: context)
            // Carbon calls handlers of the application target on the main thread.
            MainActor.assumeIsolated {
                guard let context = UnsafeRawPointer(bitPattern: address) else { return }
                Unmanaged<HotKeyCenter>.fromOpaque(context).takeUnretainedValue().actions[id]?()
            }
            return noErr
        }, 1, &type, context, &handler) == noErr
    }
}
