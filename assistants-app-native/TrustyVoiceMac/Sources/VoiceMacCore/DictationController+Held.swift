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

    /// Not when the text may be in the field already: it could go in twice.
    public var canInsertHeldText: Bool {
        guard case .held(_, let reason) = phase else { return false }
        return reason != .unconfirmed && draft == nil
    }

    /// The Insert button: into the field that has the focus at this click. The notice does not take the focus from it.
    public func insertHeldText() {
        guard canInsertHeldText, case .held(let text, _) = phase else { return }
        let field = ports.focus.focusedField()
        missingField = nil
        isInsertingHeldText = true
        phase = .inserting
        enqueue { [weak self] in
            guard let self else { return }
            let reason = await insertion.insert(text, into: field)
            isInsertingHeldText = false
            if reason == .noField { missingField = field.map { MissingField.notEditable(role: $0.role) } ?? MissingField.noElement }
            finish(text, reason, hasField: field != nil)
        }
    }

    /// For VoiceOver. Without the text itself, which other people could hear.
    public var heldAnnouncement: String? {
        guard case .held(_, let reason) = phase else { return nil }
        return [reason.title + ".", reason.line, blockedLine].compactMap { $0 }.joined(separator: " ")
    }

    /// Why a start did nothing.
    public var blockedLine: String? {
        isBlockedByHeldText ? "This text waits first: \(canInsertHeldText ? "insert, copy" : "copy") or discard it." : nil
    }
}
