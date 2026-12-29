import Foundation

/// Why the text was not put into the field, or not for certain.
public enum Reason: Equatable, Sendable {
    case accessibilityMissing, noField, focusMoved, secureField
    case clipboardUnreadable, pasteFailed, unconfirmed, stoppedEarly, tooLong, uncertain, noPause
}

/// Why: text goes in once or not at all, and the clipboard stays as it was.
/// What: puts the text on the clipboard, presses Command-V once and puts the old content back. There
/// is no second attempt and no other way in: a retry could insert the text twice.
/// Test: `TextInsertionTests`
@MainActor public final class TextInsertion {
    private let focus: any FocusReader
    private let clipboard: any Clipboard
    private let pasteKey: any PasteKey
    private let permissions: any Permissions
    private let pause: @MainActor (Duration) async -> Void
    /// Old clipboard content that is still to be put back, and the change count of our own text.
    private var owed: (content: ClipboardContent, changeCount: Int)?
    /// A text that the user copied meanwhile, and the change count at their click.
    private var waiting: (text: String, changeCount: Int, done: @MainActor () -> Void)?

    public init(focus: any FocusReader, clipboard: any Clipboard, pasteKey: any PasteKey,
                permissions: any Permissions, pause: @escaping @MainActor (Duration) async -> Void) {
        self.focus = focus
        self.clipboard = clipboard
        self.pasteKey = pasteKey
        self.permissions = permissions
        self.pause = pause
    }

    /// Nil when the text arrived. `target` is the field that had the focus when the recording started.
    public func insert(_ text: String, into target: Field?) async -> Reason? {
        guard permissions.accessibility else { return .accessibilityMissing }
        // Checked first without touching the clipboard, and again after it was written, because reading it can take time.
        if let reason = obstacle(target, now: focus.focusedField()) { return reason }
        let count = clipboard.changeCount
        // A copy that another app makes now would be lost, so it ends the insertion.
        guard let old = clipboard.content(), clipboard.changeCount == count else { return .clipboardUnreadable }
        let written = clipboard.writeTransient(text)
        owed = (old, clipboard.changeCount)
        // Nothing may come between this last look at the field and the key press.
        let now = focus.focusedField()
        if let reason = obstacle(target, now: now) {
            restoreClipboard()
            return reason
        }
        guard written, pasteKey.press() else {
            restoreClipboard()
            return .pasteFailed
        }
        let arrived = await waitForChange(of: target, from: now?.mark)
        restoreClipboard()
        return arrived ? nil : .unconfirmed
    }

    /// Also called when the app quits. Content that somebody else put there meanwhile stays.
    public func restoreClipboard() {
        guard let owed else { return }
        self.owed = nil
        let waiting = waiting
        self.waiting = nil
        let count = clipboard.changeCount
        if count == owed.changeCount { clipboard.restore(owed.content) }
        // A copy that somebody made after the user's click is the newer one and stays.
        if let waiting, count == waiting.changeCount, clipboard.write(waiting.text) { waiting.done() }
    }

    /// For a copy during an insertion. The last one asked for counts.
    func copyAfterwards(_ text: String, done: @escaping @MainActor () -> Void) {
        waiting = (text, clipboard.changeCount, done)
    }

    private func obstacle(_ target: Field?, now: Field?) -> Reason? {
        guard let now else { return target == nil ? .noField : .focusMoved }
        if now.isSecure || target?.isSecure == true { return .secureField }
        guard let target else { return .noField }
        guard now.id == target.id else { return .focusMoved }
        return now.isEditable ? nil : .noField
    }

    /// The field reads the clipboard some time after the key press, so the old content must wait.
    /// Five seconds at most; an app that shows no change by then may still have taken the text.
    private func waitForChange(of target: Field?, from before: Int?) async -> Bool {
        // An app that hangs makes each look slow, so the clock counts too, not only the rounds.
        let end = ContinuousClock.now + .seconds(5)
        for _ in 0..<100 where ContinuousClock.now < end {
            await pause(.milliseconds(50))
            if let before, let now = focus.focusedField(), now.id == target?.id, let mark = now.mark, mark != before {
                await pause(.milliseconds(150))
                return true
            }
        }
        return false
    }
}

/// Why: a line break could send a chat message or run a terminal command.
/// What: one line without control characters or double spaces.
/// Test: `lineBreaksAreNeverInserted`
public func singleLine(_ text: String) -> String {
    text.unicodeScalars
        .split { CharacterSet.whitespacesAndNewlines.contains($0) || CharacterSet.controlCharacters.contains($0) }
        .map { String(String.UnicodeScalarView($0)) }
        .joined(separator: " ")
}
