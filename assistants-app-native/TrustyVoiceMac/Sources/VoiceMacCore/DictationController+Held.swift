import Foundation

/// Why: a kept text that nobody sees looks like a missed field.
/// What: when the notice of a kept text is on the screen, and what its buttons do. Nothing here happens by itself, and no
/// key belongs to the notice.
/// Test: `HeldNoticeTests`
extension DictationController {
    /// Full shows a kept text itself, but only a user who works in Full looks at it. In every other case the text is in
    /// the notice, which floats over the app in front.
    public var needsHeldNotice: Bool {
        guard case .held = phase else { return false }
        return !(isFullVisible && fullHasKeyboard) && !isEditedInFull
    }

    /// The notice floats over another app, so it shows only the kept text, whatever panel is open. The panel comes back after it.
    public var isListInPane: Bool { isHistoryOpen && !needsHeldNotice }
    public var isEngineInPane: Bool { isPaneOpen && !needsHeldNotice }

    /// Not when the text may be in the field already: it could go in twice. Not blindly either, while the text is hidden.
    public var canInsertHeldText: Bool {
        guard case .held(_, let reason) = phase else { return false }
        return reason != .unconfirmed && draft == nil && !isHeldTextHidden
    }

    /// The Insert button: into the field that has the focus at this click. The notice does not take the focus from it.
    public func insertHeldText() {
        guard canInsertHeldText, case .held(let text, let old) = phase else { return }
        let field = ports.focus.focusedField(), oldMissing = missingField
        missingField = nil
        isInsertingHeldText = true
        isQuitAsked = false
        insertion.begin()
        phase = .inserting
        enqueue { [weak self] in
            guard let self else { return }
            let reason = await insertion.insert(text, into: field)
            isInsertingHeldText = false
            if reason == .noField { missingField = field.map { MissingField.notEditable(role: $0.role) } ?? MissingField.noElement }
            // A sleep, a lock or a quit before the key press: nothing is new, so the text is kept for the reason it had.
            if reason == .stoppedEarly { missingField = oldMissing }
            finish(text, reason == .stoppedEarly ? old : reason, heldID, hasField: field != nil)
            if isQuitAsked {
                if reason == nil { phase = .notice(.quitWaited) } else { isBlockedByHeldText = true }
            }
        }
    }

    /// Nil while it is hidden, in Full too.
    public var heldTextShown: String? {
        guard case .held(let text, _) = phase, !isHeldTextHidden else { return nil }
        return text
    }

    /// The user can go to a password field while the notice is there. macOS does not tell, so the notice asks again and
    /// again; not while the Mac is locked, because the login window protects the keyboard then.
    public func lookForPasswordField() {
        guard heldTextShown != nil, isSecure(ports.focus.focusedField()) else { return }
        hideHeldText()
    }

    func hideHeldText() {
        isHeldTextHidden = true
        history.hide(heldID)
    }

    /// For VoiceOver. Without the text itself, which other people could hear.
    public var heldAnnouncement: String? {
        guard case .held(_, let reason) = phase else { return nil }
        return [reason.title + ".", reason.line, blockedLine].compactMap { $0 }.joined(separator: " ")
    }

    /// Why a start did nothing.
    public var blockedLine: String? {
        guard isBlockedByHeldText else { return nil }
        let why = isHeldTextSaved ? "" : ", because it is not in Past Transcriptions"
        return "This text waits first\(why): \(canInsertHeldText ? "insert, copy" : "copy") or discard it."
    }

    /// Looked up in the list at each call. The user can empty the list, and a text near a password field is never in it.
    public var isHeldTextSaved: Bool {
        guard case .held(let text, _) = phase else { return false }
        return history.has(text, id: heldID)
    }

    /// The shortcut. A kept text that is safe in the list makes room for a new recording; any other one waits first, as
    /// with the buttons and the menu. The new recording gets its own target, and nothing inserts the old text later.
    func pressShortcut() {
        guard !ignoresForQuestion() else { return }
        guard draft == nil, desk.holder == nil, isHeldTextSaved else { return toggle() }
        history.setWaiting(heldID, true)
        heldID = nil
        isQuitRefused = false
        isBlockedByHeldText = false
        start()
    }

    /// Another kept text whose notice made room, and which the user has not copied since.
    public var hasEarlierText: Bool { history.entries.contains { $0.isWaiting } }

    /// The list goes with the app, so a quit asks for such a text too.
    func refusesQuitForEarlierText() -> Bool {
        isQuitRefused = hasEarlierText
        if isQuitRefused { openHistory() }
        return isQuitRefused
    }

    public var quitLine: String? {
        isQuitRefused && hasEarlierText ? "Before you quit, copy or remove the texts with an orange point: they were not inserted." : nil
    }
}

/// Why: the notice comes by itself, and a click that the user has begun to aim at the app below must not insert or
/// discard a text.
/// What: clicks count only half a second after the notice appeared, moved or changed. Times are seconds of system uptime,
/// as in an event, so a click made early does not count when the app handles it late.
/// Test: `HeldNoticeTests`
public struct NoticeClicks: Sendable {
    public static let wait = 0.5
    private var movedAt: Double?

    public init() {}
    public mutating func moved(at time: Double) { movedAt = time }
    public func counts(at time: Double) -> Bool { movedAt.map { time - $0 >= Self.wait } ?? true }
}
