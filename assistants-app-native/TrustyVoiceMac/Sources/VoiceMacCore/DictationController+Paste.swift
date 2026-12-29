/// Why: the user sees that a paste runs, and never one that does not.
/// What: the state behind the lines. Only `TextInsertion` begins it, after macOS took the key press, and the end of that
/// insertion ends it. When the text arrived, the last lines rise out while the app is idle already.
/// A copy, a kept text and a refused key never begin it.
/// Test: `PasteBandTests`
extension DictationController {
    /// False while the last lines rise out.
    public var isPasting: Bool { pasteRoll.map { $0.ended == nil } ?? false }

    public var band: Band {
        if let pasteRoll { return .pasting(pasteRoll) }
        return phase == .recording ? .recording : .idle
    }

    /// For Reduce Motion: there is nothing to rise out.
    public var calmBand: Band { !isPasting && phase != .recording ? .idle : band }

    /// Which of the two views is on the screen. The other one draws nothing: its window may never have been seen, and then
    /// macOS cannot tell that it is hidden.
    public func showsBand(isRound: Bool) -> Bool { isRound ? isMiniVisible : isFullVisible }

    /// For VoiceOver: one of the two views says it.
    public func announcesPaste(isRound: Bool) -> Bool { isPasting && showsBand(isRound: isRound) }

    /// Waits for nothing: a new recording can start at once, and its start takes the lines away.
    func endPaste(arrived: Bool) {
        guard let began = pasteRoll?.began else { return }
        guard arrived else { return pasteRoll = nil }
        let last = PasteRoll(began: began, ended: .now)
        pasteRoll = last
        pasteEnd = Task { [weak self, ports] in
            await ports.pause(.seconds(PasteLines.tail))
            if self?.pasteRoll == last { self?.pasteRoll = nil }
        }
    }
}
