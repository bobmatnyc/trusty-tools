import Foundation

/// Recognition hypotheses stay private until a complete user turn is ready.
struct PhoneVoiceTurn {
    /// Text of finished recognition requests.
    var segments: [String] = []
    /// #14218: earlier text of the running request, kept when its results started again.
    private var pieces: [PhoneHeard] = []
    private var current = PhoneHeard()
    /// A pause came before a result that added no words, so new words may still follow it.
    private var rested = false
    /// Time without a result from which the next one may hold only new words.
    static let pause = Duration.milliseconds(700)
    var addressed = false

    var words: String {
        (segments + pieces.map(\.text) + [current.text]).filter { !$0.isEmpty }.joined(separator: " ")
    }

    private static let address = #"(?i)\b(?:(?:hey|hay)[\s\p{P}]+(?:trust(?:y|ee)|trust[\s\p{P}]+(?:ee|e))\b[\s\p{P}]*)+"#
    private var carriedHey = false
    private var pendingHey: ContinuousClock.Instant?

    /// `span` is the audio the text covers, in seconds of its request; nil when the recognizer gave no times.
    /// `paused`: at least `pause` passed since the last result. `reported`: when this one came, on the clock of `span`.
    mutating func observe(_ text: String, waiting: Bool, final: Bool, span: ClosedRange<Double>? = nil,
                          paused: Bool = false, reported: Double = 0) -> Bool {
        let now = ContinuousClock.now
        let continuesAddress = waiting && pendingHey.map { $0.duration(to: now) < .seconds(2) } == true
        let hypothesis = (continuesAddress || carriedHey) ? "Hey " + text : text
        let options: String.CompareOptions = waiting || addressed ? [.regularExpression] : [.regularExpression, .anchored]
        let prefix = hypothesis.range(of: Self.address, options: options)
        let found = prefix != nil
        let remainder = prefix.map { String(hypothesis[$0.upperBound...]) } ?? text
        if waiting && !found {
            // On-device partials can replace “Hey” with “Trustee” before the
            // recognizer sends a final result. Keep only a recent trailing cue.
            if !text.isEmpty {
                pendingHey = text.range(of: #"(?i)\b(?:hey|hay)[\s\p{P}]*$"#, options: .regularExpression) == nil ? nil : now
            }
            return false
        }
        pendingHey = nil
        if found {
            addressed = true
            carriedHey = carriedHey || continuesAddress
        }
        let clean = remainder.trimmingCharacters(in: .whitespacesAndNewlines)
        if !clean.isEmpty {
            merge(PhoneHeard(text: clean, span: span, reported: reported), paused: paused, final: final)
        }
        if final {
            closeRequest()
            addressed = false
            carriedHey = false
        }
        return found
    }

    /// Saves the running request's words, also when its last result has no text (#14218).
    mutating func closeRequest() {
        guard !current.text.isEmpty else { return }
        segments += pieces.map(\.text) + [current.text]
        pieces = []
        current = PhoneHeard()
        addressed = false
        carriedHey = false
    }

    /// Why: #14218: a result may extend or correct the text, repeat all of it, or start again after a pause.
    /// What: without a pause it replaces the text; after one the text stays unless the result contains it.
    /// A last result comes after a pause as a rule and respells its words, so it always replaces them,
    /// unless its audio starts after they were reported.
    /// Test: `PhoneDictationWordsTests`.
    private mutating func merge(_ next: PhoneHeard, paused: Bool, final: Bool) {
        let paused = paused || rested
        rested = false
        guard !current.text.isEmpty else { current = next; return }
        let extends = next.extends(current)
        let onlyNew = final && next.span.map { $0.lowerBound > current.reported } == true
        // The result holds the earlier pieces too: this one replaces them all.
        for index in pieces.indices {
            let earlier = PhoneHeard(text: pieces[index...].map(\.text).joined(separator: " "))
            let joined = PhoneHeard(text: earlier.text + " " + current.text)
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

    static func matchesPlayback(_ text: String, reference: String) -> Bool {
        let words = text.lowercased().split { !$0.isLetter && !$0.isNumber }
        let echo = reference.lowercased().split { !$0.isLetter && !$0.isNumber }
        guard !words.isEmpty, words.count <= echo.count else { return false }
        return (0...(echo.count - words.count)).contains { offset in
            echo[offset..<(offset + words.count)].elementsEqual(words)
        }
    }
}

/// One recognition result: its text and the audio it covers.
struct PhoneHeard {
    var text = ""
    var span: ClosedRange<Double>?
    /// When the result came, in seconds of its request.
    var reported = 0.0

    var words: [String] {
        text.lowercased().split { !$0.isLetter && !$0.isNumber }.map(String.init)
    }

    /// Nil when either result has no times.
    func begins(before other: PhoneHeard) -> Bool? {
        guard let span, let earlier = other.span else { return nil }
        return span.lowerBound < earlier.upperBound
    }

    /// True for a longer or corrected version of `old`, false for new words after it.
    func replaces(_ old: PhoneHeard, extends: Bool, paused: Bool) -> Bool {
        if let span, let before = old.span {
            let gap = span.lowerBound - before.upperBound
            if gap >= 0.5 { return false }
            if gap >= 0 { return extends }
        }
        // Overlapping times prove nothing after a pause: the clock may have started again at zero.
        return !paused || extends
    }

    /// True when this text begins with all words of `old`. In an `old` of three words or more,
    /// one of them may have a new spelling, such as "to" and "two". After two equal words,
    /// digits in place of a word also count, whatever follows them.
    func extends(_ old: PhoneHeard) -> Bool {
        let before = old.words, after = words
        guard after.count >= before.count else { return false }
        let changed = zip(before, after).filter { $0 != $1 }
        guard let index = before.indices.first(where: { before[$0] != after[$0] }) else { return true }
        let was = before[index], now = after[index]
        // Words such as "twenty" may turn into digits once more words follow.
        if index >= 2, now.contains(where: \.isNumber), !was.contains(where: \.isNumber) { return true }
        // `difference` counts the letters that must go or come.
        return changed.count == 1 && before.count >= 3
            && Double(Array(now).difference(from: Array(was)).count) <= 0.4 * Double(was.count + now.count)
    }
}

/// Why: #13447: the microphone opens as soon as a reply ends, and may still hear the end of it in the room.
/// What: takes out words of the reply that were heard only in the first `tail` after it. Any voice after
/// that is the user's, so the same words then count.
/// Test: `PhoneDictationStartTests`.
struct PhoneEcho {
    static let tail = Duration.milliseconds(320)
    let reference: String
    let ended: ContinuousClock.Instant
    /// The echo as the recognizer wrote it.
    private var heard: [String] = []

    init(reference: String, ended: ContinuousClock.Instant = .now) {
        self.reference = reference
        self.ended = ended
    }

    mutating func removed(from text: String, voiced: ContinuousClock.Instant?) -> String {
        let words = text.split(whereSeparator: \.isWhitespace)
        if voiced.map({ ended.duration(to: $0) <= Self.tail }) ?? true, PhoneVoiceTurn.matchesPlayback(text, reference: reference) {
            heard = PhoneHeard(text: text).words
            return ""
        }
        guard !heard.isEmpty, PhoneHeard(text: words.prefix(heard.count).joined(separator: " ")).words == heard else { return text }
        return words.dropFirst(heard.count).joined(separator: " ")
    }
}

/// Only frames captured after the paused output has drained are eligible for recognition.
struct PhoneInterruptionGate {
    enum Phase { case off, playing, draining, confirming }
    private(set) var phase = Phase.off
    private var remaining = 0.0
    private var voiced = 0.0
    var confirmed: Bool { phase == .confirming && voiced >= 0.12 }

    mutating func monitor(_ enabled: Bool) {
        phase = enabled ? .playing : .off
        voiced = 0
    }

    mutating func didPause(tail: Double) {
        phase = .draining
        remaining = tail
        voiced = 0
    }

    mutating func retainForRecognition(rms: Float, seconds: Double) -> Bool {
        switch phase {
        case .off, .playing: return false
        case .draining:
            remaining -= seconds
            if remaining <= 0 { phase = .confirming }
            return false
        case .confirming:
            voiced = rms > 0.012 ? voiced + seconds : 0
            return true
        }
    }
}
