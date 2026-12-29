/// Why: the user sees that a paste runs, and never one that does not.
/// What: the state behind the lines. Only `TextInsertion` begins it, after macOS took the key press, and the end of that
/// insertion ends it. A copy, a kept text and a refused key never begin it.
/// Test: `PasteBandTests`
extension DictationController {
    public var isPasting: Bool { pasteRoll != nil }

    public var band: Band {
        if let pasteRoll { return .pasting(pasteRoll) }
        return phase == .recording ? .recording : .idle
    }

    /// For VoiceOver: one of the two views says it, the one that is on the screen.
    public func announcesPaste(isRound: Bool) -> Bool { isPasting && (isRound ? isMiniVisible : isFullVisible) }

    func endPaste() {
        if pasteRoll != nil { pasteRoll = nil }
    }
}
