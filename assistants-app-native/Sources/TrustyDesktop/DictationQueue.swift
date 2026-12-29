import Foundation

/// What became of one recording: `words` is nil when nothing could recognize it, and `note` is for the user.
typealias RecordingOutcome = (words: String?, note: String?)

/// Why: a recognition can take longer than its composer is on screen, and longer than the next dictation.
/// Its words, their order, the user's notes and a waiting message need one owner (#14631).
/// What: the recordings of one message box, from `open` until their words are in the box, always in the order in
/// which they were spoken. A message waits for the recordings that were open when Send was pressed. When one of
/// them has failed, or they take too long, it is held back with a note. Running recordings keep the queue alive.
/// Test: `ModelDictationTests`.
@MainActor @Observable final class DictationQueue {
    static let heldNote = "The message was not sent."

    /// Recordings are numbered from 1; the last one may still be listening.
    private var opened = 0
    private var settled = 0
    /// True from the start of a recording until the last words are in the box.
    var busy: Bool { settled < opened }

    /// What the user must know of the recordings since the box was last idle.
    private(set) var notes: [String] = []
    /// The message was held back because the words take too long.
    private(set) var late = false

    @ObservationIgnored private var message: (() -> Void)?
    /// The last recording that belongs to `message`.
    @ObservationIgnored private var target = 0
    @ObservationIgnored private var limit: Task<Void, Never>?
    @ObservationIgnored private var failed = false
    @ObservationIgnored private var last: Task<Void, Never>?

    /// A recording begins. The one before it must be closed.
    func open() {
        if !busy { notes = [] }
        opened += 1
    }

    /// The open recording has these words now. Without an earlier recording they are in the box on return.
    func close(_ words: String, deliver: ((String) -> Void)?) {
        if settled + 1 == opened { settle(opened, (words, nil), deliver) }
        else { close({ (words, nil) }, deliver: deliver) }
    }

    /// The open recording has ended, and `recognize` makes its words.
    func close(_ recognize: @escaping @MainActor () async -> RecordingOutcome, deliver: ((String) -> Void)?) {
        let number = opened, earlier = last
        last = Task {
            let outcome = await recognize()
            await earlier?.value
            settle(number, outcome, deliver)
        }
    }

    /// Runs `action` after the words of all recordings so far. After `wait` it is held back; the words still come.
    func send(within wait: Duration, _ action: @escaping () -> Void) {
        message = action
        target = opened
        late = false
        limit?.cancel()
        limit = Task {
            do { try await Task.sleep(for: wait) } catch { return }
            guard !Task.isCancelled else { return } // The words settled, or a new wait began, just as this one ended.
            message = nil
            late = true
        }
    }

    /// The user has read them.
    func clearNotes() { notes = [] }

    /// Nothing that was said is wanted any more.
    func drop() {
        message = nil
        limit?.cancel()
        last?.cancel()
        last = nil
        settled = opened
        notes = []
        late = false
        failed = false
    }

    private func settle(_ number: Int, _ outcome: RecordingOutcome, _ deliver: ((String) -> Void)?) {
        guard number > settled else { return } // Dropped.
        settled = number
        if let note = outcome.note { notes.append(note) }
        if let words = outcome.words {
            if !words.isEmpty { deliver?(words) }
        } else { failed = true }
        if settled >= target { settleMessage() }
        if !busy { failed = false }
    }

    private func settleMessage() {
        limit?.cancel()
        late = false
        guard let message else { return }
        self.message = nil
        if failed {
            failed = false
            notes.append(Self.heldNote)
        } else { message() }
    }
}
