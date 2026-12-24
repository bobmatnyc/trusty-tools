import SwiftUI

/// Unsent text and files, by thread.
///
/// Why: the phone and the Mac drop their `ChatStore` when they lock; unsent words must outlive that.
/// What: one in-memory box that a new store can take over. Nothing here is written to disk.
/// Test: `testDraftsOutliveTheirStore`, `testLockKeepsUnsentWordsAndFilesForTheSameEnrollmentOnly`.
@MainActor @Observable
final class DraftBox {
    var drafts: [ThreadKey: String] = [:]
    var attachments: [ThreadKey: [DraftAttachment]] = [:]
    /// The caret or selection to restore when a thread's box is built again.
    @ObservationIgnored var selections: [ThreadKey: NSRange] = [:]

    func selection(_ key: ThreadKey) -> Binding<NSRange?> {
        Binding(get: { self.selections[key] }, set: { self.selections[key] = $0 })
    }

    /// Adds spoken words after any text already in the thread's box.
    func append(_ words: String, to key: ThreadKey) {
        drafts[key] = VoiceDelivery.appending(words, to: drafts[key, default: ""])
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
