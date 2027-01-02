import Foundation
import LocalSpeech
import VoiceMacCore

/// Why: the limits for quiet speech must come from numbers, not from a guess.
/// What: runs each clip through the real Whisper, in the order of the names, and prints one line at once, with tabs between
/// the values, so that a stopped run keeps what it has. It judges nothing; the script counts the lines.
/// Test: `scripts/remote-model-test.sh measure`
@MainActor func measure(_ waves: [URL], with engine: any Transcriber) async throws {
    print(["CLIP", "name", "seconds", "loudest", "background", "rise", "no-speech", "mean-log", "compression", "temperature",
           "rule", "today", "words", "right", "expected", "added", "text"].joined(separator: "\t"))
    for wave in waves {
        let expected = try expectedWords(of: wave)
        let start = ContinuousClock.now
        let heard = try await recognize(wave, with: engine)
        let seconds = start.duration(to: .now) / .seconds(1)
        let change = words(heard.text).difference(from: expected)
        let added = change.insertions.count, right = expected.count - change.removals.count
        let numbers = heard.numbers, hasText = !heard.text.isEmpty
        // "none": no words. "loud": the rule says nothing above the limit for speech.
        var rule = "none", today = "none"
        if hasText {
            rule = numbers.quietVerdict.map { String(describing: $0) } ?? "loud"
            today = heard.isUncertain ? "held" : "inserted"
        }
        let line: [String] = [
            "CLIP", wave.deletingPathExtension().lastPathComponent, String(format: "%.2f", seconds),
            shown(numbers.loudest), shown(numbers.background), shown(numbers.rise), shown(numbers.noSpeech),
            shown(numbers.meanLogProbability), shown(numbers.compression), shown(numbers.temperature),
            rule, today, heard.isComplete ? verdict(heard.text, right, added, of: expected.count) : "FAILED",
            String(right), String(expected.count), String(added),
            heard.text.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        ]
        print(line.joined(separator: "\t"))
        fflush(nil)
    }
}

/// Right: at least 8 of 10 words, and at most 2 of 10 more than were spoken. A text without any expected word is invented.
private func verdict(_ text: String, _ right: Int, _ added: Int, of expected: Int) -> String {
    if expected == 0 { return text.isEmpty ? "NOTHING" : "INVENTED" }
    if text.isEmpty { return "EMPTY" }
    return right * 10 >= expected * 8 && added * 10 <= expected * 2 ? "RIGHT" : "WRONG"
}

/// Six digits, because a no-speech probability can be tiny. "-" is a missing value.
private func shown(_ value: Float?) -> String { value.map { String(format: "%.6g", Double($0)) } ?? "-" }
