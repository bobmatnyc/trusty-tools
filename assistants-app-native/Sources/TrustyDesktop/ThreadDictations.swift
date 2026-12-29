import Observation

/// Why: the composer of a conversation goes away with a change of the conversation, but a model can still be
/// making its words. When the user comes back, Send must wait for them, and a relaunch would lose them (#14631).
/// What: the dictation of each composer on screen, and of each closed one until its words are delivered. An ended
/// one stays until its conversation is opened again, so that its notes are seen.
/// Test: `testComingBackShowsTheRunningRecognitionAndSendWaitsForIt`, `testARunningDictationBlocksARelaunch`.
@MainActor @Observable final class ThreadDictations {
    private var kept: [ThreadKey: DesktopDictation] = [:]

    /// True while words are still on their way into any box.
    var busy: Bool { kept.values.contains { $0.active } }

    func keep(_ dictation: DesktopDictation, for key: ThreadKey, shown: Bool) {
        if shown || dictation.active { kept[key] = dictation }
        else if kept[key] === dictation { kept[key] = nil }
    }

    subscript(key: ThreadKey) -> DesktopDictation? { kept[key] }
}
