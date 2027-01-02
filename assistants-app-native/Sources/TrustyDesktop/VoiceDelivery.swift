import SwiftUI

/// Unsent text and files, by thread.
///
/// Why: the phone and the Mac drop their `ChatStore` when they lock; unsent words must outlive that.
/// What: one in-memory box that a new store can take over. Nothing here is written to disk;
/// only `ShortcutRunner` leaves a sealed copy of one text while a shortcut runs (#14459).
/// Files still being prepared finish here too, in their own thread (#14350).
/// Test: `testDraftsOutliveTheirStore`, `testLockKeepsUnsentWordsAndFilesForTheSameEnrollmentOnly`.
@MainActor @Observable
final class DraftBox {
    var drafts: [ThreadKey: String] = [:] {
        didSet {
            if let kept, drafts[kept.key] != kept.text { dropKept(kept.key) }
            untouched = untouched.filter { drafts[$0, default: ""].hasPrefix(sending[$0, default: ""]) }
            dictated = dictated.filter { !Self.blank(drafts[$0, default: ""]) } // #14811: an emptied box is typed again
        }
    }
    /// Why: a dictated "yes" that the owner sends from the box must not grant with no Touch ID (#14811).
    /// What: the threads whose box has held dictated words since it was last empty. Such a box is sent marked
    /// spoken, even after the owner edits it, since the box cannot tell which words are still dictated ones.
    /// Test: `testTheBoxIsSpokenFromDictationUntilItIsEmpty`, `testATurnCarriesTypedOrSpokenAsItWasGiven`.
    @ObservationIgnored private(set) var dictated: Set<ThreadKey> = []
    /// Notes that dictated words joined the thread's box; `append` notes its own words.
    func noteDictated(_ key: ThreadKey) {
        if !Self.blank(drafts[key, default: ""]) { dictated.insert(key) }
    }
    /// The mark of a turn: spoken for words heard in a conversation or a box with dictated words, else typed.
    func input(of key: ThreadKey, voice: Bool) -> ChatAPI.TurnInput {
        voice || dictated.contains(key) ? .spoken : .typed
    }
    private static func blank(_ text: String) -> Bool { text.allSatisfy(\.isWhitespace) }
    /// The text of which a sealed copy is on the device, and what deletes that copy (#14459).
    @ObservationIgnored var kept: (key: ThreadKey, text: String, drop: @MainActor () -> Void)?
    /// The text on its way to the Mac. It is still in `drafts` until the receipt, and must not be kept.
    @ObservationIgnored var sending: [ThreadKey: String] = [:]
    /// The threads whose box has begun with the text in `sending` ever since it was sent.
    @ObservationIgnored private var untouched: Set<ThreadKey> = []
    func sends(_ text: String, of key: ThreadKey) {
        sending[key] = text
        untouched.insert(key)
        dropKept(key)
    }
    /// The Mac has `text`. What was said or typed after it stays in the box, and nothing else (#14631).
    /// A box in which the sent text itself was changed is a new message and stays whole.
    /// So does one with a sealed copy: a change would delete the only copy of the later words on the device.
    /// Test: `testOnlyWhatCameAfterTheMessageStaysInTheBox`, `testAReceiptNeverDeletesTheSealedCopyOfLaterWords`.
    func accepted(_ text: String, of key: ThreadKey) {
        guard kept?.key != key, untouched.remove(key) != nil, let draft = drafts[key], draft.hasPrefix(text) else { return }
        drafts[key] = String(draft.dropFirst(text.count).drop(while: \.isWhitespace))
    }
    /// The text is sent or no longer the same: an old copy must not bring it back.
    private func dropKept(_ key: ThreadKey) {
        guard let kept, kept.key == key else { return }
        self.kept = nil
        kept.drop()
    }
    /// Turns that the Mac stored and never started. Here, so that a lock does not turn them into waiting ones (#13125).
    @ObservationIgnored var unopened: [ThreadKey: Set<String>] = [:]
    var attachments: [ThreadKey: [DraftAttachment]] = [:]
    /// The caret or selection to restore when a thread's box is built again.
    @ObservationIgnored var selections: [ThreadKey: NSRange] = [:]

    func selection(_ key: ThreadKey) -> Binding<NSRange?> {
        Binding(get: { self.selections[key] }, set: { self.selections[key] = $0 })
    }

    @ObservationIgnored private var queues: [ThreadKey: AttachmentImports] = [:]
    var importing: Bool { queues.values.contains { $0.busy } }

    func imports(_ key: ThreadKey) -> AttachmentImports {
        if let queue = queues[key] { return queue }
        let queue = AttachmentImports { [weak self] in self?.add([$0], to: key) }
        queues[key] = queue
        return queue
    }

    /// The reason when the files are not added.
    func add(_ files: [DraftAttachment], to key: ThreadKey) -> String? {
        guard attachments[key, default: []].count + imports(key).items.count + files.count <= DraftAttachment.maxCount else {
            return "You can attach up to five files to a message."
        }
        if let invalid = files.first(where: { $0.data.isEmpty || $0.data.count > DraftAttachment.maxBytes }) {
            return invalid.label + " must be nonempty and no larger than 5 MB."
        }
        attachments[key, default: []].append(contentsOf: files)
        return nil
    }

    /// The thread is deleted.
    func discard(_ key: ThreadKey) {
        queues.removeValue(forKey: key)?.cancelAll()
        drafts[key] = nil
        attachments[key] = nil
        unopened[key] = nil
    }

    /// Adds spoken words after any text already in the thread's box.
    func append(_ words: String, to key: ThreadKey) {
        drafts[key] = VoiceDelivery.appending(words, to: drafts[key, default: ""])
        if !Self.blank(words) { noteDictated(key) } // #14811: no words heard leaves a typed box typed
    }
}

/// The store's view of its box.
extension ChatStore {
    var drafts: [ThreadKey: String] {
        get { draftBox.drafts }
        set { draftBox.drafts = newValue }
    }
    var attachments: [ThreadKey: [DraftAttachment]] {
        get { draftBox.attachments }
        set { draftBox.attachments = newValue }
    }

    func addAttachments(_ files: [DraftAttachment], to key: ThreadKey) {
        guard !files.isEmpty else { return }
        errors[key] = draftBox.add(files, to: key)
    }
}

/// Why: spoken words send by themselves only in interactive mode (#13703); every other path fills the box.
/// What: the one place that decides between a send and the box, for the Mac, iPhone and iPad.
/// Test: `VoiceDeliveryTests`, `PhoneVoiceDeliveryTests`.
enum VoiceDelivery {
    static func appending(_ words: String, to draft: String) -> String {
        if draft.isEmpty { return words }
        if words.isEmpty { return draft }
        return draft + (draft.last?.isWhitespace == true ? "" : " ") + words
    }

    /// Sends `words` only while `interactive` holds at the moment of the send; otherwise, and when the
    /// send is not accepted, the words go into the thread's box.
    @MainActor
    static func deliver(_ words: String, to key: ThreadKey, in store: ChatStore,
                        interactive: () -> Bool, onAccepted: ((String) -> Void)? = nil) async {
        guard !words.isEmpty else { return }
        if interactive(), store.messages[key] == nil {
            await store.load(key)
            if store.messages[key] == nil {
                store.errors[key] = "Couldn’t load this thread. Your dictation is in the message box."
            }
        }
        guard interactive(), store.messages[key] != nil else {
            store.draftBox.append(words, to: key)
            return
        }
        var accepted = false
        await store.send(key, voiceText: words) { turn in
            accepted = true
            onAccepted?(turn)
        }
        if !accepted { store.draftBox.append(words, to: key) }
    }
}
