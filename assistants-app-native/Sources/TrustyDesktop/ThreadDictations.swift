/// Why: the composer of a conversation goes away with a change of the conversation, but a model can still be
/// making its words. When the user comes back, Send must wait for them (#14631).
/// What: keeps such a dictation for its conversation until its next composer has gone too.
/// Test: `testComingBackShowsTheRunningRecognitionAndSendWaitsForIt`.
@MainActor final class ThreadDictations {
    private var parked: [ThreadKey: DesktopDictation] = [:]

    /// Called when a composer goes away. Nothing is kept of a dictation that has ended.
    func park(_ dictation: DesktopDictation, for key: ThreadKey) {
        parked[key] = dictation.recognizing ? dictation : nil
    }

    subscript(key: ThreadKey) -> DesktopDictation? { parked[key] }
}
