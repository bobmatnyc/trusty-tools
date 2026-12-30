import Foundation

/// Why the text was not put into the field, or not for certain.
public enum Reason: Equatable, CaseIterable, Sendable {
    case accessibilityMissing, noField, focusMoved, secureField
    case clipboardUnreadable, pasteFailed, unconfirmed, stoppedEarly, tooLong, uncertain, noPause
    /// Uncertain only because the sound was quiet.
    case tooQuiet
}

/// Why: text goes in once or not at all, and the clipboard stays as it was.
/// What: puts the text on the clipboard, presses Command-V once and puts the old content back. There
/// is no second attempt and no other way in: a retry could insert the text twice. Only the look at the field before
/// the key press is repeated, for up to a second, while the app gives no answer.
/// Test: `TextInsertionTests`
@MainActor public final class TextInsertion {
    private let focus: any FocusReader
    private let clipboard: any Clipboard
    private let pasteKey: any PasteKey
    private let permissions: any Permissions
    private let pause: @MainActor (Duration) async -> Void
    private let now: @MainActor () -> ContinuousClock.Instant
    /// Old clipboard content that is still to be put back, and the change count of our own text.
    private var owed: (content: ClipboardContent, changeCount: Int)?
    /// A text that the user copied meanwhile, and the change count at their click.
    private var waiting: (text: String, changeCount: Int, done: @MainActor () -> Void)?
    /// The Mac was locked, or the app quits, before the key press.
    private var isStopped = false
    /// Called right after macOS took the key press, so it cannot make the paste later.
    var pressed: @MainActor () -> Void = {}
    /// When this insertion asks no more; set by the first look without an answer.
    private var lastLook: ContinuousClock.Instant?

    public init(focus: any FocusReader, clipboard: any Clipboard, pasteKey: any PasteKey,
                permissions: any Permissions, pause: @escaping @MainActor (Duration) async -> Void,
                now: @escaping @MainActor () -> ContinuousClock.Instant = { .now }) {
        self.focus = focus
        self.clipboard = clipboard
        self.pasteKey = pasteKey
        self.permissions = permissions
        self.pause = pause
        self.now = now
    }

    /// To be called when the user asks for an insertion, which starts a moment later. A stop in between counts.
    func begin() { isStopped = false }

    /// Nil when the text arrived. `target` is the field that had the focus when the recording started.
    public func insert(_ text: String, into target: Field?) async -> Reason? {
        guard !isStopped else { return .stoppedEarly }
        guard permissions.accessibility else { return .accessibilityMissing }
        lastLook = nil
        // Checked first without touching the clipboard, and again after it was written, because reading it can take time.
        let first = await look(for: target)
        // Our text is not on the clipboard yet, so a copy that the user asked for meanwhile goes there now.
        writeWaitingCopy(ifStill: clipboard.changeCount)
        if let reason = obstacle(target, now: first) { return isStopped ? .stoppedEarly : reason }
        let count = clipboard.changeCount
        // A copy that another app makes now would be lost, so it ends the insertion.
        guard let old = clipboard.content(), clipboard.changeCount == count else { return .clipboardUnreadable }
        let written = clipboard.writeTransient(text)
        owed = (old, clipboard.changeCount)
        // Nothing may come between this last look at the field and the key press but the check of the clipboard.
        let last = await look(for: target)
        if let reason = obstacle(target, now: last) {
            let isReplaced = last == nil && !hasOurText
            restoreClipboard()
            return isStopped ? .stoppedEarly : isReplaced ? .clipboardUnreadable : reason
        }
        // A slow app can hold the look for a second, long enough for a copy by another app.
        guard hasOurText else {
            restoreClipboard()
            return .clipboardUnreadable
        }
        guard written, pasteKey.press() else {
            restoreClipboard()
            return .pasteFailed
        }
        pressed()
        let arrived = await waitForChange(of: target, from: last?.mark)
        restoreClipboard()
        return arrived ? nil : .unconfirmed
    }

    /// The Mac is locked or the app quits. A key that was pressed already is not taken back.
    func stop() { isStopped = true }

    /// Also called when the app quits. Content that somebody else put there meanwhile stays.
    public func restoreClipboard() {
        let count = clipboard.changeCount
        if let owed, count == owed.changeCount { clipboard.restore(owed.content) }
        owed = nil
        writeWaitingCopy(ifStill: count)
    }

    /// A copy that somebody made after the user's click is the newer one and stays.
    private func writeWaitingCopy(ifStill count: Int) {
        let waiting = waiting
        self.waiting = nil
        if let waiting, count == waiting.changeCount, clipboard.write(waiting.text) { waiting.done() }
    }

    /// For a copy during an insertion. The last one asked for counts.
    func copyAfterwards(_ text: String, done: @escaping @MainActor () -> Void) {
        waiting = (text, clipboard.changeCount, done)
    }

    /// False when somebody else copied something after our text was put there; Command-V would paste that.
    private var hasOurText: Bool { owed.map { $0.changeCount == clipboard.changeCount } ?? true }

    /// A busy app can leave a look without an answer, which does not mean that the user went elsewhere. Any answer ends
    /// the search, also that of another field. After a pause everything can be different, so it is checked before the look:
    /// this returns right after the look.
    private func look(for target: Field?) async -> Field? {
        if let field = focus.focusedField() { return field }
        // Without a target nothing can go in, so there is nothing to wait for.
        guard target != nil else { return nil }
        let end = lastLook ?? now() + .seconds(1)
        lastLook = end
        for _ in 0..<20 {
            await pause(.milliseconds(50))
            // The Mac may have slept in the pause, so the clock is read after it.
            guard !isStopped, hasOurText, now() < end else { return nil }
            if let field = focus.focusedField() { return field }
        }
        return nil
    }

    private func obstacle(_ target: Field?, now: Field?) -> Reason? {
        guard let now else {
            // Without an answer the protected keyboard is the only sign of a password field.
            if focus.isKeyboardProtected { return .secureField }
            return target == nil ? .noField : .focusMoved
        }
        if now.isSecure || target?.isSecure == true { return .secureField }
        guard let target else { return .noField }
        guard now.id == target.id else { return .focusMoved }
        return now.isEditable ? nil : .noField
    }

    /// The field reads the clipboard some time after the key press, so the old content must wait.
    /// Five seconds at most; an app that shows no change by then may still have taken the text.
    private func waitForChange(of target: Field?, from before: Int?) async -> Bool {
        // An app that hangs makes each look slow, so the clock counts too, not only the rounds.
        let end = now() + .seconds(5)
        for _ in 0..<100 where now() < end {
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
