import Foundation
import LocalSpeech

/// A piece of recognized text with its place in the sound, in seconds.
public struct SpokenPart: Equatable, Sendable {
    public let text: String
    public let start: Double
    public let end: Double
    /// Of the window the piece is from.
    public let window: WindowNumbers

    public init(_ text: String, from start: Double, to end: Double, window: WindowNumbers = WindowNumbers()) {
        self.text = text
        self.start = start
        self.end = end
        self.window = window
    }
}

/// Why: Whisper invents sentences such as "Thank you." where nobody speaks. They must never reach the user's field,
/// but real words that are only quiet must not get lost.
/// What: a `Recognizer` that says where it heard each part. Only silence is left out, before and after the
/// recognition. Quiet sound makes the text uncertain, so that it is kept and not inserted; so does a long stretch
/// without a pause, where a word may be missing. Marks and descriptions of noise are no words; a part in round
/// brackets can be both, so it is uncertain. One exception: a quiet recording that the rule of `QuietSpeech` accepts is not
/// uncertain and goes in without a question. Rarely that can be a sentence that nobody said.
/// Test: `SpokenPartTests`, `QuietSpeechTests`
public protocol PartRecognizer: Recognizer {
    /// `edges` are the samples at which a long sound is cut, in order; empty when it is not cut.
    func parts(of samples: [Float], edges: [Int]) async throws -> [SpokenPart]
}

extension PartRecognizer {
    public func text(of samples: [Float]) async throws -> String { try await recognition(of: samples).text }

    public func recognition(of samples: [Float]) async throws -> Recognition {
        try await recognition(of: samples, quietRuleIsOn: QuietSpeech.isSwitchedOn)
    }

    func recognition(of samples: [Float], quietRuleIsOn: Bool) async throws -> Recognition {
        let sound = Loudness(samples)
        guard !sound.isSilent else { return Recognition("", numbers: RecognitionNumbers(sound, [])) }
        let windows = SoundWindows(samples)
        var text = "", doubts: Set<Doubt> = [], kept: [SpokenPart] = []
        if !sound.hasSpeech { doubts.insert(.quietRecording) }
        if windows.hasLongStretch { doubts.insert(.noPause) }
        let all = try await parts(of: samples, edges: windows.edges)
        // A part without words must not end the search for the sound of the part before it.
        let found = all.map { (part: $0, words: Words($0.text)) }.filter { !$0.words.text.isEmpty }
        for (index, (part, words)) in found.enumerated() {
            let next = index + 1 < found.count ? found[index + 1].part : nil
            guard !sound.isSilent(from: part, to: next) else { continue }
            text += words.text
            kept.append(part)
            if let doubt = sound.doubt(about: part) { doubts.insert(doubt) }
            if words.isInRoundBrackets { doubts.insert(.roundBrackets) }
        }
        text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return Recognition("", numbers: RecognitionNumbers(sound, all)) }
        // Only the windows of words that stay.
        var numbers = RecognitionNumbers(sound, kept)
        numbers.quietVerdict = QuietSpeech.verdict(on: numbers, doubts: doubts)
        if quietRuleIsOn, numbers.quietVerdict == .insert { doubts = [] }
        return Recognition(text, isUncertain: !doubts.isEmpty, mayMissWords: windows.hasLongStretch, doubts: doubts, numbers: numbers)
    }
}

/// The words of one part.
private struct Words {
    /// Without `<|0.00|>` and other marks, and without "[Music]" at the start. Empty when only "[Music]",
    /// "*sighs*" or dots are left.
    let text: String
    let isInRoundBrackets: Bool

    init(_ part: String) {
        let plain = part.replacing(/<\|[^|]*\|>/, with: "").replacing(/^(\s*\[[^\]]*\])+/, with: "")
        let words = plain.replacing(/\[[^\]]*\]|\*[^*]*\*/, with: "")
        text = Self.areWords(words) ? plain : ""
        isInRoundBrackets = !Self.areWords(words.replacing(/\([^)]*\)/, with: ""))
    }

    private static func areWords(_ text: String) -> Bool { text.contains { $0.isLetter || $0.isNumber } }
}

/// How loud each tenth of a second is, as the root of the mean square.
struct Loudness {
    /// Pieces of 0.1 s and the limit 0.02 for speech are the values of `EnergyVAD` in WhisperKit 1.2.0.
    private static let piece = 1_600
    static let speech: Float = 0.02
    /// About -50 dB, where the wave is flat too.
    static let silence: Float = 0.003
    private let pieces: [Float]
    let loudest: Float
    /// The level that a tenth of all pieces stay below. Nil without sound, or when a piece is not finite.
    let background: Float?

    init(_ samples: [Float]) {
        pieces = Self.levels(samples, piece: Self.piece)
        loudest = pieces.max() ?? 0
        let isKnown = !pieces.isEmpty && pieces.allSatisfy(\.isFinite)
        background = isKnown ? max(pieces.sorted()[pieces.count / 10], QuietSpeech.Limit.background) : nil
    }

    static func levels(_ samples: [Float], piece: Int) -> [Float] {
        stride(from: 0, to: samples.count, by: piece).map { start in
            let end = min(start + piece, samples.count)
            // Double, so that rounding does not lift a sound over a limit.
            var sum = 0.0
            for index in start..<end { sum += Double(samples[index]) * Double(samples[index]) }
            return Float((sum / Double(end - start)).squareRoot())
        }
    }

    var isSilent: Bool { loudest <= Self.silence }
    var hasSpeech: Bool { loudest > Self.speech }

    /// True when nothing sounds from the start of `part` up to the tenth in which `next` starts, or up to the
    /// end. The end of `part` does not count: WhisperKit can give a last sentence none, and its start can lie in
    /// the pause before it. With times that make no sense the answer is false, so that no words get lost.
    func isSilent(from part: SpokenPart, to next: SpokenPart?) -> Bool {
        guard let first = place(of: part)?.lowerBound else { return false }
        var end = pieces.count
        if let next {
            guard next.start.isFinite else { return false }
            end = piece(at: next.start)
        }
        return first < end && pieces[first..<end].allSatisfy { $0 <= Self.silence }
    }

    /// A doubt when the place is quieter than speech, and less than a tenth of the loudest sound.
    func doubt(about part: SpokenPart) -> Doubt? {
        guard let place = place(of: part) else { return .partWithoutPlace }
        if pieces[place].contains(where: { $0 >= min(Self.speech, loudest / 10) }) { return nil }
        return part.start == part.end ? .quietPartWithoutEnd : .quietPart
    }

    /// See `RecognitionNumbers.rise`. Nil when the background or the place is not known.
    func rise(of part: SpokenPart) -> Float? {
        guard let background, let place = place(of: part) else { return nil }
        let levels = pieces[place].sorted(by: >), tenths = QuietSpeech.Limit.tenths
        return levels.count >= tenths ? levels[tenths - 1] / background : 0
    }

    /// Nil when the times are not finite, reversed or after the sound.
    private func place(of part: SpokenPart) -> ClosedRange<Int>? {
        guard part.start.isFinite, part.end.isFinite, part.start <= part.end else { return nil }
        let first = piece(at: part.start)
        return first < pieces.count ? first...min(piece(at: part.end), pieces.count - 1) : nil
    }

    /// 0 before the sound, `pieces.count` after it. `seconds` must be finite.
    private func piece(at seconds: Double) -> Int { Int(min(max(seconds * 10, 0), Double(pieces.count))) }
}
