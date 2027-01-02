import AppKit
import ApplicationServices
import Carbon.HIToolbox
import VoiceMacCore

/// Why: text goes only into the field that had the focus at the start, and never into a password field.
/// What: reads the focused element through Accessibility, and in the window of this app through AppKit, because the
/// app would wait for its own answer. The same element keeps the same `id`.
/// Test: by hand on a Mac; `FakeMac` stands in for it in tests.
@MainActor final class AccessibilityFocus: FocusReader {
    private var known: [(element: AXUIElement, id: Int)] = []
    private var nextID = 0
    private weak var ownOwner: NSObject?
    private var ownID = 0
    private let system = AXUIElementCreateSystemWide()

    /// An app that hangs must not hang this one.
    init() { AXUIElementSetMessagingTimeout(system, 0.5) }

    func frontApp() -> Int32? { NSWorkspace.shared.frontmostApplication?.processIdentifier }

    var isKeyboardProtected: Bool { IsSecureEventInputEnabled() }

    /// macOS draws the file panel in another process, so its fields are not fields of this app.
    private var ownKeyWindow: NSWindow? { NSApplication.shared.keyWindow.flatMap { $0 is NSSavePanel ? nil : $0 } }

    func focusedField() -> Field? {
        let window = ownKeyWindow
        if FocusWay.choose(frontApp: frontApp(), ownApp: getpid(), hasKeyWindow: window != nil) == .ownWindow {
            return ownField(in: window)
        }
        guard let element = focusedElement() else { return nil }
        var owner: pid_t = 0
        guard AXUIElementGetPid(element, &owner) == .success, owner != getpid() else { return nil }
        AXUIElementSetMessagingTimeout(element, 0.5)
        let role = string(element, kAXRoleAttribute)
        let isSecure = string(element, kAXSubroleAttribute) == kAXSecureTextFieldSubrole as String
            || isKeyboardProtected
        let textRoles = [kAXTextFieldRole, kAXTextAreaRole, kAXComboBoxRole] as [String]
        return Field(id: id(of: element), isSecure: isSecure,
                     isEditable: role.map(textRoles.contains) == true || canSet(element, kAXSelectedTextAttribute), mark: mark(element),
                     role: role)
    }

    func askForSecureField() -> Task<SecureAnswer, Never> {
        let asked = ContinuousClock.now, inputs = inputCount, window = ownKeyWindow
        if FocusWay.choose(frontApp: frontApp(), ownApp: getpid(), hasKeyWindow: window != nil) == .ownWindow {
            let isSecure = ownField(in: window)?.isSecure == true
            return Task { isSecure ? .password : .noPassword }
        }
        guard let front = frontApp() else { return Task { .unknown } }
        let (answers, answer) = AsyncStream<SecureAnswer>.makeStream()
        // A thread of its own: a busy engine must not make the first look late.
        DispatchQueue.global(qos: .userInitiated).async {
            answer.yield(PasswordCheck.answer(elapsed: { asked.duration(to: .now) }, inputs: { Self.countInputs() - inputs },
                                              isSame: { CFEqual($0, $1) }, look: { Self.lookAtFocus(front) }))
            answer.finish()
        }
        return Task {
            // Not `first(where:)`: it runs outside the main actor, and Swift 6 lets no closure of the main actor go there.
            for await answer in answers { return answer }
            return .unknown
        }
    }

    /// Off the main thread, with elements of its own. The same way as `focusedElement`, but an error is not an empty answer.
    private nonisolated static func lookAtFocus(_ front: pid_t) -> FocusLook<AXUIElement> {
        let system = AXUIElementCreateSystemWide()
        AXUIElementSetMessagingTimeout(system, 0.5)
        var (reply, found) = ask(system, kAXFocusedUIElementAttribute)
        if reply != .value, front != getpid() {
            let app = AXUIElementCreateApplication(front)
            AXUIElementSetMessagingTimeout(app, 0.5)
            (reply, found) = ask(app, kAXFocusedUIElementAttribute)
        }
        if reply == .absent { return .nothing }
        guard let found, CFGetTypeID(found) == AXUIElementGetTypeID() else { return .failed }
        let place = found as! AXUIElement
        var owner: pid_t = 0
        guard AXUIElementGetPid(place, &owner) == .success else { return .failed }
        // A place of this app, which would wait for its own answer.
        guard owner != getpid() else { return .nothing }
        AXUIElementSetMessagingTimeout(place, 0.5)
        let (kind, subrole) = ask(place, kAXSubroleAttribute)
        if kind == .absent { return .found(place, isPassword: false) }
        guard let subrole = subrole as? String else { return .failed }
        return .found(place, isPassword: subrole == kAXSecureTextFieldSubrole as String)
    }

    private nonisolated static func ask(_ element: AXUIElement, _ name: String) -> (FocusReply, CFTypeRef?) {
        var value: CFTypeRef?
        let error = AXUIElementCopyAttributeValue(element, name as CFString, &value)
        return (FocusReply(error), value)
    }

    /// Asks the app in front only, and waits less than `focusedField`, because this runs without a wish of the user. A window of
    /// this app gets no cue.
    func focusedPlace() -> FocusedPlace? {
        guard let app = frontApp(), app != getpid() else { return nil }
        let front = AXUIElementCreateApplication(app)
        AXUIElementSetMessagingTimeout(front, 0.2)
        guard let place = element(front, kAXFocusedUIElementAttribute) else { return nil }
        AXUIElementSetMessagingTimeout(place, 0.2)
        guard let role = string(place, kAXRoleAttribute) else { return nil }
        return FocusedPlace(role: role, isSecure: string(place, kAXSubroleAttribute) == kAXSecureTextFieldSubrole as String,
                            canSetValue: canSet(place, kAXValueAttribute), canSetSelection: canSet(place, kAXSelectedTextAttribute))
    }

    /// The field for a speaker's name, or any other text field of the active window of this app.
    private func ownField(in window: NSWindow?) -> Field? {
        guard let view = window?.firstResponder as? NSTextView else { return nil }
        // One text view serves all fields of a window; its delegate is the field.
        let owner = (view.isFieldEditor ? view.delegate as? NSObject : nil) ?? view
        if owner !== ownOwner {
            nextID += 1
            (ownOwner, ownID) = (owner, nextID)
        }
        var hasher = Hasher()
        hasher.combine(view.string)
        hasher.combine(view.selectedRange())
        return Field(id: ownID, isSecure: owner is NSSecureTextField || isKeyboardProtected, isEditable: view.isEditable,
                     mark: hasher.finalize(), role: (view.isFieldEditor ? kAXTextFieldRole : kAXTextAreaRole) as String,
                     isOwn: true)
    }

    func frontAppKind() -> AppKind {
        let app = NSWorkspace.shared.frontmostApplication
        if app?.processIdentifier == getpid() { return .own }
        let bundle = app?.bundleURL.flatMap { Bundle(url: $0) }
        return AppKind(principalClass: bundle?.object(forInfoDictionaryKey: "NSPrincipalClass") as? String,
                       bundleIdentifier: app?.bundleIdentifier)
    }

    func reveal(_ method: FieldSwitch, within seconds: Float) {
        // This app would wait for its own answer.
        guard let app = frontApp(), app != getpid() else { return }
        let element = AXUIElementCreateApplication(app)
        AXUIElementSetMessagingTimeout(element, seconds)
        switch method {
        case .manual: AXUIElementSetAttributeValue(element, "AXManualAccessibility" as CFString, kCFBooleanTrue)
        case .readRole: _ = value(element, kAXRoleAttribute)
        case .enhanced: AXUIElementSetAttributeValue(element, "AXEnhancedUserInterface" as CFString, kCFBooleanTrue)
        }
    }

    /// Needs no permission and tells nothing about which key it was.
    var inputCount: Int { Self.countInputs() }

    /// A number that macOS keeps anyway. Asks no app, so any thread can read it.
    private nonisolated static func countInputs() -> Int {
        [CGEventType.keyDown, .leftMouseDown, .rightMouseDown].reduce(0) {
            $0 + Int(CGEventSource.counterForEventType(.combinedSessionState, eventType: $1))
        }
    }

    private func focusedElement() -> AXUIElement? {
        if let element = element(system, kAXFocusedUIElementAttribute) { return element }
        guard let app = frontApp(), app != getpid() else { return nil }
        let front = AXUIElementCreateApplication(app)
        AXUIElementSetMessagingTimeout(front, 0.5)
        return element(front, kAXFocusedUIElementAttribute)
    }

    private func id(of element: AXUIElement) -> Int {
        if let found = known.first(where: { CFEqual($0.element, element) }) { return found.id }
        nextID += 1
        known = known.suffix(31) + [(element, nextID)]
        return nextID
    }

    /// Length and caret are enough and cheap; a terminal's whole text can be large.
    private func mark(_ element: AXUIElement) -> Int? {
        var hasher = Hasher()
        let length = value(element, kAXNumberOfCharactersAttribute) as? Int
        var range = CFRange()
        let selection = value(element, kAXSelectedTextRangeAttribute)
        if let length, let selection, CFGetTypeID(selection) == AXValueGetTypeID(),
           AXValueGetValue(selection as! AXValue, .cfRange, &range) {
            hasher.combine(length)
            hasher.combine(range.location)
            hasher.combine(range.length)
        } else if let text = string(element, kAXValueAttribute) {
            hasher.combine(text)
        } else {
            return nil
        }
        return hasher.finalize()
    }

    private func canSet(_ element: AXUIElement, _ name: String) -> Bool {
        var settable: DarwinBoolean = false
        return AXUIElementIsAttributeSettable(element, name as CFString, &settable) == .success
            && settable.boolValue
    }

    private func value(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
        var value: CFTypeRef?
        return AXUIElementCopyAttributeValue(element, name as CFString, &value) == .success ? value : nil
    }

    private func string(_ element: AXUIElement, _ name: String) -> String? { value(element, name) as? String }

    private func element(_ element: AXUIElement, _ name: String) -> AXUIElement? {
        guard let found = value(element, name), CFGetTypeID(found) == AXUIElementGetTypeID() else { return nil }
        return (found as! AXUIElement)
    }
}
