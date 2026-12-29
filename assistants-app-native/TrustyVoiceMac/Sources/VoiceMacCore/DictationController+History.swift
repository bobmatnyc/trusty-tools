/// Why: the list helps when a text went to the wrong place or nowhere.
/// What: opening, reading and copying change neither the recording nor its target field.
/// Test: `HistoryTests`
extension DictationController {
    public func toggleHistory() { isHistoryOpen.toggle() }

    public func openHistory() {
        openPane()
        isHistoryOpen = true
        section = .history
    }

    /// The newest entry, for "Copy Last Text" in the menu.
    public var lastText: String? { history.entries.first?.text }

    public func copyLastText() {
        if let entry = history.entries.first { copyPastText(entry.id) }
    }

    /// While a text goes in, the clipboard belongs to that insertion, and the app in front could paste
    /// this text instead. The copy then follows right after the old content came back.
    public func copyPastText(_ id: Int) {
        guard let entry = history.entries.first(where: { $0.id == id }) else { return }
        if phase != .inserting { copiedID = nil }
        copy(entry.text) { [weak self] in
            self?.copiedID = id
            self?.history.setWaiting(id, false)
        }
    }

    /// For every text that the user copies. `done` is called once the text is on the clipboard.
    public func copy(_ text: String, done: @escaping @MainActor () -> Void) {
        if phase == .inserting {
            insertion.copyAfterwards(text, done: done)
        } else if ports.clipboard.write(text) {
            done()
        }
    }

    public func removePastText(_ id: Int) { history.remove(id) }

    public func clearHistory() { history.clear() }
}
