/// Why: the cue must not look at what the user wrote, only at whether text can go there.
/// What: the kind of the element with the focus. It has no room for a text, a length or a caret.
/// Test: `ReadyCueTests`
public struct FocusedPlace: Equatable, Sendable {
    public let role: String?
    public let isSecure: Bool
    /// Whether its app lets others set its text, or the selected part of it.
    public let canSetValue: Bool, canSetSelection: Bool

    public init(role: String?, isSecure: Bool, canSetValue: Bool, canSetSelection: Bool) {
        self.role = role
        self.isSecure = isSecure
        self.canSetValue = canSetValue
        self.canSetSelection = canSetSelection
    }

    /// Stricter than the search at a start: a text field that cannot be changed gets no cue. A slider has a value too, so that
    /// alone is not enough.
    public var acceptsText: Bool {
        guard !isSecure else { return false }
        return canSetSelection || canSetValue && role.map(["AXTextField", "AXTextArea", "AXComboBox"].contains) == true
    }
}

/// Why: the user wants to know before the first word whether their text will have a place.
/// What: a quiet cue on the folded Mini while the focus is in a field that takes text. It says only that a dictation can
/// start: it starts none, asks no app to show its fields, and the insertion looks at the field itself. When the cue is
/// not certain it is off.
/// Test: `ReadyCueTests`
extension DictationController {
    public static let readyWords = "Ready to dictate"

    /// The focus is watched only while the cue could be seen.
    public var wantsReadyCue: Bool {
        phase == .idle && draft == nil && desk.holder == nil && isMiniVisible && !isAccessibilityMissing
    }

    public var isReadyToDictate: Bool {
        guard wantsReadyCue, placeAcceptsText, !isKeyboardProtected else { return false }
        // Nil until the app has looked at the engine.
        return (model == nil || model == .ready) && ports.permissions.microphone != .denied
    }

    /// The focus went to another field or app, or `wantsReadyCue` changed. An app can name its field some time later, and
    /// without telling, so an empty answer is asked again three times.
    public func focusChanged() {
        cueWork?.cancel()
        cueWork = nil
        guard !lookAtPlace(), wantsReadyCue else { return }
        cueWork = Task { [weak self, ports] in
            for wait in [200, 800, 1_500] {
                await ports.pause(.milliseconds(wait))
                guard !Task.isCancelled, let self, !self.lookAtPlace() else { return }
            }
        }
    }

    /// Off at once when a dictation starts, so that an old answer never shows after it.
    func forgetPlace() {
        cueWork?.cancel()
        cueWork = nil
        if placeAcceptsText { placeAcceptsText = false }
    }

    /// Nobody tells when an app begins or ends to protect the keyboard, so this is asked from time to time.
    func refreshKeyboardProtection() {
        let isProtected = ports.focus.isKeyboardProtected
        if isProtected != isKeyboardProtected { isKeyboardProtected = isProtected }
    }

    private func lookAtPlace() -> Bool {
        refreshKeyboardProtection()
        let accepts = wantsReadyCue && ports.focus.focusedPlace()?.acceptsText == true
        if accepts != placeAcceptsText { placeAcceptsText = accepts }
        return accepts
    }
}
