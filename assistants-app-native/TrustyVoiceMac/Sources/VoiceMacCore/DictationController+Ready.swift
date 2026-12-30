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
        return canSetSelection || canSetValue && hasTextRole
    }

    /// Also one that takes no text from here, such as a password.
    var isField: Bool { isSecure || canSetSelection || hasTextRole }

    private var hasTextRole: Bool { role.map(["AXTextField", "AXTextArea", "AXComboBox"].contains) == true }
}

/// Whether an app will tell when its focus moves. `notYet`: it does not answer now, as while it starts.
public enum WatchAnswer: Sendable { case attached, notYet, refused }

/// Why: the user wants to know before the first word whether their text will have a place.
/// What: a quiet cue on the folded Mini while the focus is in a field that takes text. It says only that a dictation can
/// start: it starts none, and the insertion looks at the field itself. When the cue is not certain
/// it is off.
/// Test: `ReadyCueTests`
extension DictationController {
    public static let readyWords = "Ready to dictate"

    /// The focus is watched only while the cue could be seen, and not while the last lines of a paste rise out.
    public var wantsReadyCue: Bool {
        phase == .idle && pasteRoll == nil && draft == nil && desk.holder == nil && isMiniVisible && !isAccessibilityMissing
    }

    public var isReadyToDictate: Bool {
        guard wantsReadyCue, placeAcceptsText, !isKeyboardProtected else { return false }
        // Nil until the app has looked at the engine.
        return (model == nil || model == .ready) && ports.permissions.microphone != .denied
    }

    /// Another app is in front, or `wantsReadyCue` has begun. Nothing is looked at before `attach` could make this app tell about
    /// its focus: without that nobody would take the cue away again. An app that has just started may not answer yet.
    public func appChanged(to app: Int32, attach: @escaping @MainActor (Int32) -> WatchAnswer) {
        stopWatching()
        guard wantsReadyCue, !watch(app, attach(app)) else { return }
        cueWork = Task { [weak self, ports] in
            for wait in [1, 2, 4, 8] {
                await ports.pause(.seconds(wait))
                guard !Task.isCancelled, let self, self.wantsReadyCue, !self.watch(app, attach(app)) else { return }
            }
        }
    }

    /// True when there is nothing more to try.
    private func watch(_ app: Int32, _ answer: WatchAnswer) -> Bool {
        guard answer == .attached else { return answer == .refused }
        watchedApp = app
        focusChanged()
        return true
    }

    /// Nobody tells about the focus any more.
    public func stopWatching() {
        watchedApp = nil
        forgetPlace()
    }

    /// macOS can give its number to another app later.
    public func appEnded(_ app: Int32) {
        askedApps.remove(app)
        if watchedApp == app { stopWatching() }
    }

    /// The focus of the watched app went elsewhere. An app can name its field some time later, and without telling, so an empty
    /// answer is asked again three times.
    public func focusChanged() {
        cueWork?.cancel()
        cueWork = nil
        let first = lookAtPlace()
        guard first != .takesText, wantsReadyCue, watchedApp != nil else { return }
        cueWork = Task { [weak self, ports] in
            var seen = first
            for wait in [200, 800, 1_500] {
                guard !Task.isCancelled else { return }
                if seen == .noField { self?.askForFields() }
                await ports.pause(.milliseconds(wait))
                guard !Task.isCancelled, let self else { return }
                seen = self.lookAtPlace()
                if seen == .takesText { return }
            }
        }
    }

    /// Apps with web content hide their fields until asked. Once for each launch, and never with the heavy switch, which can
    /// disturb how other programs move the windows of the app. A start of a dictation asks in its own way.
    private func askForFields() {
        guard wantsReadyCue, let app = watchedApp, ports.focus.frontApp() == app, askedApps.insert(app).inserted else { return }
        let kind = ports.focus.frontAppKind()
        guard kind == .chromium || kind == .electron else { return }
        for method in kind.switches(before: 0) { ports.focus.reveal(method, within: 0.2) }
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

    private enum Look { case takesText, noField, neutral }

    private func lookAtPlace() -> Look {
        refreshKeyboardProtection()
        var look = Look.neutral
        if wantsReadyCue, !isKeyboardProtected, let watchedApp, ports.focus.frontApp() == watchedApp {
            let place = ports.focus.focusedPlace()
            look = place?.acceptsText == true ? .takesText : place?.isField == true ? .neutral : .noField
        }
        let accepts = look == .takesText
        if accepts != placeAcceptsText { placeAcceptsText = accepts }
        return look
    }
}
