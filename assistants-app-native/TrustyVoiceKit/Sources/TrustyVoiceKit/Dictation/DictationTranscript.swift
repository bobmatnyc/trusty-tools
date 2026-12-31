import Foundation

/// Why: a recognizer's results may extend or correct the text, repeat all of it, or start again
/// after a pause. Replacing or adding every time loses or doubles words.
/// What: the words of one dictation over all its requests, from the results in their order.
/// Test: `DictationWordsTests`
struct DictationTranscript {
    /// Time without a result from which the next one may hold only new words.
    static let pause = Duration.milliseconds(700)

    /// Text of finished requests.
    private var segments: [String] = []
    /// Earlier text of the running request, kept when its results started again.
    private var pieces: [HeardText] = []
    private var current = HeardText()
    /// A pause came before a result that added no words, so new words may still follow it.
    private var rested = false

    var words: String {
        (segments + pieces.map(\.text) + [current.text]).filter { !$0.isEmpty }.joined(separator: " ")
    }

    /// `paused`: at least `pause` passed since the last result. `reported`: when this one came, in
    /// seconds of its request, the clock of `RecognitionResult.span`.
    mutating func observe(_ result: RecognitionResult, paused: Bool, reported: Double) {
        let clean = result.text.trimmingCharacters(in: .whitespacesAndNewlines)
        if !clean.isEmpty {
            merge(HeardText(text: clean, span: result.span, reported: reported), paused: paused, final: result.isFinal)
        }
        if result.isFinal { closeRequest() }
    }

    /// Saves the running request's words, also when its last result has no text.
    mutating func closeRequest() {
        guard !current.text.isEmpty else { return }
        segments += pieces.map(\.text) + [current.text]
        pieces = []
        current = HeardText()
    }

    /// Without a pause a result replaces the text; after one the text stays unless the result
    /// contains it. A last result comes after a pause as a rule and respells its words, so it
    /// always replaces them, unless its audio starts after they were reported.
    private mutating func merge(_ next: HeardText, paused: Bool, final: Bool) {
        let paused = paused || rested
        rested = false
        guard !current.text.isEmpty else { current = next; return }
        let extends = next.extends(current)
        let onlyNew = final && next.span.map { $0.lowerBound > current.reported } == true
        // The result holds the earlier pieces too: this one replaces them all.
        for index in pieces.indices {
            let earlier = HeardText(text: pieces[index...].map(\.text).joined(separator: " "))
            let joined = HeardText(text: earlier.text + " " + current.text)
            // The current words may be respelled in a last result; the earlier ones then show that it holds all.
            let respelled = final && next.extends(earlier) && next.words.count > earlier.words.count
                && !current.extends(earlier)
            if !onlyNew, next.begins(before: pieces[index]) ?? !extends, next.extends(joined) || respelled {
                pieces.removeSubrange(index...)
                current = next
                return
            }
        }
        // A last result that only repeats an earlier piece adds nothing.
        if final, !onlyNew, !extends, pieces.contains(where: {
            next.extends($0) && $0.words.count == next.words.count && next.begins(before: $0) != false
        }) { return }
        rested = paused && next.words.count <= current.words.count
        let replaces = final ? !onlyNew : next.replaces(current, extends: extends, paused: paused)
        if !replaces {
            pieces.append(current)
            rested = false
        }
        current = next
    }
}
