import Foundation

/// A recognizer can finalize "Hey Trusty" before the user starts the question.
struct WakeUtterance {
    private(set) var awake = false
    private var needsPrefix = true
    private(set) var words = ""

    private(set) var originalDraft = ""
    var composedDraft: String {
        if originalDraft.isEmpty { return words }
        if words.isEmpty { return originalDraft }
        return originalDraft + (originalDraft.last?.isWhitespace == true ? "" : " ") + words
    }

    mutating func updateDraft(with hypothesis: String, current: String, final: Bool = false) -> String? {
        let owned = current == composedDraft
        let previouslyAwake = awake
        transcribe(hypothesis, final: final)
        if !previouslyAwake && awake {
            if !owned { originalDraft = current }
            inviteFollowUp()
            return composedDraft
        }
        return owned ? composedDraft : nil
    }

    private static let prefixPattern = #"(?i)^\s*hey[\s\p{P}]+(?:trusty|trustee)\b[\s\p{P}]*"#

    // Apple can keep room conversation and a later invocation in one result.
    // A fresh spoken phrase may start after a pause within that result.
    static func addressedText(_ text: String, afterPausesAt offsets: [Int]) -> String? {
        let full = text as NSString
        for offset in [0] + offsets where offset >= 0 && offset < full.length {
            let candidate = full.substring(from: offset)
            if candidate.range(of: prefixPattern, options: .regularExpression) != nil { return candidate }
        }
        return nil
    }

    mutating func transcribe(_ text: String, final: Bool = false) {
        if let prefix = text.range(of: Self.prefixPattern, options: .regularExpression) {
            awake = true
            var remainder = String(text[prefix.upperBound...])
            while let repeated = remainder.range(of: Self.prefixPattern, options: .regularExpression) {
                remainder = String(remainder[repeated.upperBound...])
            }
            // Apple may echo the incomplete name after recognizing the full invocation.
            words = !final && remainder.lowercased() == "trust" ? "" : remainder
        } else if needsPrefix {
            awake = false
            words = ""
        } else {
            words = text
        }
        words = words.trimmingCharacters(in: .whitespacesAndNewlines)
        if !final && !words.isEmpty {
            let tokens = words.lowercased().split { !$0.isLetter }.joined(separator: " ")
            if !tokens.isEmpty && ["hey trusty", "hey trustee"].contains(where: { $0.hasPrefix(tokens) }) {
                words = ""
            }
        }
    }

    static func excludingEcho(_ text: String, alternatives: [String], playback: String) -> String {
        let cleaned = excludingEcho(text, playback: playback)
        guard !cleaned.isEmpty, !playback.isEmpty, cleaned == text,
              text.split(whereSeparator: \.isWhitespace).count <= 3 else { return cleaned }
        // Apple can rank a short homophone above the exact words coming out of the speaker.
        for candidate in alternatives {
            let count = candidate.split(whereSeparator: \.isWhitespace).count
            if (2...3).contains(count), excludingEcho(candidate, playback: playback).isEmpty { return "" }
        }
        return cleaned
    }

    /// Remove a leading run of playback words picked up by the microphone.
    static func excludingEcho(_ transcript: String, playback: String) -> String {
        guard !playback.isEmpty else { return transcript }
        func normalized(_ word: Substring) -> String {
            let token = word.lowercased().filter { $0.isLetter || $0.isNumber }
            let digits = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"]
            if token.count == 1, let digit = Int(token) { return digits[digit] }
            return token
        }
        let words = transcript.split(whereSeparator: { $0.isWhitespace })
        let echo = playback.split(whereSeparator: { $0.isWhitespace }).map(normalized)
        let tokens = words.map(normalized)
        guard !tokens.isEmpty else { return "" }
        // Short speaker bleed can be recognized as a repeated, clipped word
        // (for example “read read” while Marin says “ready”).
        if tokens.count <= 3, let first = tokens.first, first.count >= 3,
           tokens.allSatisfy({ $0 == first }), echo.contains(where: {
               $0 == first || ($0.count == first.count + 1 && $0.hasPrefix(first))
           }) { return "" }

        // Align a prefix even when the recognizer drops, repeats, or substitutes
        // a word inside Marin's sentence. Require matching words after a gap so
        // a new question at the boundary stays intact.
        func overlap(_ heard: [String], _ reference: [String]) -> Int {
            var longest = 0
            for start in reference.indices {
                var i = 0
                var j = start
                var matches = 0
                var end = 0
                var afterGap = false
                var streak = 0
                while i < heard.count && j < reference.count {
                    if heard[i] == reference[j] {
                        matches += 1
                        i += 1
                        j += 1
                        streak += 1
                        if !afterGap || streak >= 2 { end = i }
                    } else {
                        afterGap = true
                        streak = 0
                        guard i + 1 < heard.count, j + 1 < reference.count else { break }
                        if heard[i] == reference[j + 1] { j += 1 }
                        else if heard[i + 1] == reference[j] { i += 1 }
                        else if heard[i + 1] == reference[j + 1] { i += 1; j += 1 }
                        else { break }
                    }
                }
                if matches == end || (matches >= 3 && matches * 4 >= end * 3) {
                    longest = max(longest, end)
                }
            }
            return longest
        }

        let prefix = overlap(tokens, echo)
        if prefix == words.count { return "" }
        var first = prefix >= 2 ? prefix : 0
        // Overlapping voices can cause the recognizer to repeat the end of its
        // last phrase ("at eight, to eight"). Keep corrections to a new value.
        if prefix >= 3, first + 1 < tokens.count,
           ["to", "at", "the"].contains(tokens[first]),
           tokens[first + 1] == tokens[prefix - 1] {
            first += 2
        }
        if first == words.count { return "" }
        let remainder = Array(tokens[first...])
        let suffix = overlap(Array(remainder.reversed()), Array(echo.reversed()))
        let last = words.count - (suffix >= 3 ? suffix : 0)
        guard first < last else { return "" }
        return String(transcript[words[first].startIndex..<words[last - 1].endIndex])
    }

    mutating func inviteFollowUp(wakeOnly: Bool = false) {
        guard !wakeOnly else { return }
        awake = true
        needsPrefix = false
    }

    mutating func startManually(draft: String) {
        self = WakeUtterance()
        originalDraft = draft
        inviteFollowUp()
    }

    mutating func nextRecognition() {
        needsPrefix = !awake
    }
}
