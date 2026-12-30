/// Why: the user sees at once that the recording has ended and that the app works, and never a paste that does not run.
/// What: the state behind the lines. The end of a recording begins it, and it goes on through the writing and the paste. Only
/// `TextInsertion` makes it a paste, after macOS took the key press; the words follow that. When the text arrived, the last
/// lines rise out while the app is idle already. In every other case the lines go at once. The Insert button of a kept text
/// begins them with the key press. A copy never does.
/// Test: `PasteBandTests`, `PasteAfterStopTests`
extension DictationController {
    /// False while the app still writes, and while the last lines rise out.
    public var isPasting: Bool { pasteRoll.map { $0.isPaste && $0.ended == nil } ?? false }

    public var band: Band {
        if let pasteRoll { return .rolling(pasteRoll) }
        return phase == .recording ? .recording : .idle
    }

    /// For Reduce Motion: there is nothing to rise out.
    public var calmBand: Band { pasteRoll?.ended != nil ? .idle : band }

    /// Which of the two views is on the screen. The other one draws nothing: its window may never have been seen, and then
    /// macOS cannot tell that it is hidden.
    public func showsBand(isRound: Bool) -> Bool { isRound ? isMiniVisible : isFullVisible }

    /// For VoiceOver: one of the two views says it.
    public func announcesPaste(isRound: Bool) -> Bool { isPasting && showsBand(isRound: isRound) }

    /// An hourglass only before a recording. After it the lines say that the app works, and the symbol is the next one already.
    public var busySymbol: String {
        switch phase {
        case .transcribing, .inserting: "mic.fill"
        case .idle, .starting, .preparing, .recording, .notice, .held: "hourglass"
        }
    }

    /// After macOS took the key press.
    func beginPaste() { pasteRoll = PasteRoll(began: pasteRoll?.began ?? .now, isPaste: true) }

    /// For each way out without a paste: a kept text, nothing heard, an error, a cancel.
    func dropLinesWithoutWork() {
        switch phase {
        case .transcribing, .inserting: break
        case .idle, .starting, .preparing, .recording, .notice, .held:
            if let pasteRoll, pasteRoll.ended == nil { self.pasteRoll = nil }
        }
    }

    /// Waits for nothing: a new recording can start at once, and its start takes the lines away.
    func endPaste(arrived: Bool) {
        guard let began = pasteRoll?.began else { return }
        guard arrived else { return pasteRoll = nil }
        let last = PasteRoll(began: began, isPaste: true, ended: .now)
        pasteRoll = last
        pasteEnd = Task { [weak self, ports] in
            await ports.pause(.seconds(PasteLines.tail))
            if self?.pasteRoll == last { self?.pasteRoll = nil }
        }
    }
}
