import Foundation

/// Recognition hypotheses stay private until a complete user turn is ready.
struct PhoneVoiceTurn {
    var segments: [String] = []
    var current = ""
    var addressed = false

    var words: String { (segments + [current]).filter { !$0.isEmpty }.joined(separator: " ") }

    private static let address = #"(?i)\b(?:(?:hey|hay)[\s\p{P}]+(?:trust(?:y|ee)|trust[\s\p{P}]+(?:ee|e))\b[\s\p{P}]*)+"#
    private var carriedHey = false
    private var pendingHey: ContinuousClock.Instant?

    mutating func observe(_ text: String, waiting: Bool, final: Bool) -> Bool {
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
        if !clean.isEmpty || (!final && !addressed) { current = clean }
        if final {
            if !current.isEmpty { segments.append(current) }
            current = ""
            addressed = false
            carriedHey = false
        }
        return found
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
