import Foundation

/// Recognition hypotheses stay private until a complete user turn is ready.
struct PhoneVoiceTurn {
    /// Text of finished recognition requests.
    var segments: [String] = []
    /// #14218: earlier text of the running request, kept when its results started again.
    private var pieces: [PhoneHeard] = []
    private var current = PhoneHeard()
    var addressed = false

    var words: String {
        (segments + pieces.map(\.text) + [current.text]).filter { !$0.isEmpty }.joined(separator: " ")
    }

    private static let address = #"(?i)\b(?:(?:hey|hay)[\s\p{P}]+(?:trust(?:y|ee)|trust[\s\p{P}]+(?:ee|e))\b[\s\p{P}]*)+"#
    private var carriedHey = false
    private var pendingHey: ContinuousClock.Instant?

    /// `span` is the audio the text covers, in seconds of its request; nil when the recognizer gave no times.
    mutating func observe(_ text: String, waiting: Bool, final: Bool, span: ClosedRange<Double>? = nil) -> Bool {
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
            merge(PhoneHeard(text: clean, span: span), whole: found ? hypothesis : clean, final: final)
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
    /// What: compares it with the text it could replace, by audio time and by likeness; in doubt it keeps the words.
    /// Test: `PhoneDictationWordsTests`.
    private mutating func merge(_ next: PhoneHeard, whole: String, final: Bool) {
        guard !current.text.isEmpty else { current = next; return }
        // `whole` still has the wake phrase, which earlier text may hold misheard.
        let likeness = max(next.likeness(to: current), PhoneHeard(text: whole).likeness(to: current))
        for index in pieces.indices {
            let joined = PhoneHeard(text: (pieces[index...].map(\.text) + [current.text]).joined(separator: " "))
            let score = next.likeness(to: joined)
            let overlaps = next.begins(before: pieces[index]) ?? (score > likeness)
            if score >= PhoneHeard.same, overlaps {
                pieces.removeSubrange(index...)
                current = next
                return
            }
        }
        if final, likeness < PhoneHeard.same, pieces.contains(where: {
            next.likeness(to: $0) >= PhoneHeard.same && $0.likeness(to: next) >= PhoneHeard.same
                && next.begins(before: $0) != false
        }) { return }
        if !next.replaces(current, likeness: likeness) { pieces.append(current) }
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

    /// Likeness from which a text is a correction, and from which it repeats the same words.
    static let alike = 0.6, same = 0.85

    /// Nil when either result has no times.
    func begins(before other: PhoneHeard) -> Bool? {
        guard let span, let earlier = other.span else { return nil }
        return span.lowerBound < earlier.upperBound
    }

    /// True for a longer or corrected version of `old`, false for new words after it.
    func replaces(_ old: PhoneHeard, likeness: Double) -> Bool {
        let alike = likeness >= Self.alike
        guard let span, let before = old.span else { return alike }
        let gap = span.lowerBound - before.upperBound
        if gap >= 0.5 { return false }
        return alike || (gap < 0 && span.upperBound >= before.upperBound)
    }

    /// How well this text's beginning matches all of `old`, 0 to 1, by the letters they share in order.
    /// A much shorter text scores 0: a correction does not drop most of the words.
    func likeness(to old: PhoneHeard) -> Double {
        let before = Self.letters(old.text), after = Self.letters(text)
        guard !before.isEmpty else { return 1 }
        guard Double(after.count) >= 0.6 * Double(before.count) else { return 0 }
        let shared = zip(before, after).prefix(while: { $0 == $1 }).count
        let left = Array(before[shared...])
        let right = Array(after[shared...].prefix(2 * before.count))
        var best = Double(2 * shared) / Double(before.count + shared)
        var row = [Int](repeating: 0, count: left.count + 1)
        for (offset, letter) in right.enumerated() {
            var diagonal = 0
            for index in left.indices {
                let above = row[index + 1]
                row[index + 1] = left[index] == letter ? diagonal + 1 : max(above, row[index])
                diagonal = above
            }
            let matched = shared + row[left.count]
            best = max(best, Double(2 * matched) / Double(before.count + shared + offset + 1))
        }
        return best
    }

    private static func letters(_ text: String) -> [Unicode.Scalar] {
        text.lowercased().unicodeScalars.filter { $0.properties.isAlphabetic || $0.properties.numericType != nil }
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
