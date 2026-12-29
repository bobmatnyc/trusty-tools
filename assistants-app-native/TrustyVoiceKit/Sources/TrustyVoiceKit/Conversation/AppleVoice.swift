import AVFAudio
import Foundation

/// Why: the system's usual voice is often the simplest one, although the user has installed a better one.
/// What: a voice of the system, and the choice among the installed ones. A voice of the user's own region comes first,
/// whatever its quality, because the accent matters more; without one, the other regions of the language count. Then come
/// the best quality, the region of the system's usual voice, that voice itself and the first identifier. Novelty and
/// personal voices and those of other makers never count, not even as the usual voice. The list is read again at each
/// call, so a voice that was removed gives way to the next one.
/// Test: `VoiceChoiceTests`; the real list and the sound need a device.
public struct AppleVoice: Sendable, Equatable {
    public enum Quality: Int, Sendable { case standard, enhanced, premium }

    public let identifier: String
    /// As the system shows it. It may name the quality too.
    public let name: String
    public let language: String
    public let quality: Quality
    /// A novelty or personal voice.
    let isSpecial: Bool

    public init(identifier: String, name: String, language: String, quality: Quality) {
        self.init(identifier: identifier, name: name, language: language, quality: quality, isSpecial: false)
    }

    init(identifier: String, name: String, language: String, quality: Quality, isSpecial: Bool) {
        self.identifier = identifier
        self.name = name
        self.language = language
        self.quality = quality
        self.isSpecial = isSpecial
    }

    private init(_ voice: AVSpeechSynthesisVoice) {
        let quality: Quality = switch voice.quality {
        case .premium: .premium
        case .enhanced: .enhanced
        default: .standard
        }
        self.init(identifier: voice.identifier, name: voice.name, language: voice.language, quality: quality,
                  isSpecial: !voice.voiceTraits.isDisjoint(with: [.isNoveltyVoice, .isPersonalVoice]))
    }

    /// The voice with which `AppleSpeechSource` speaks now. Nil when the system has none for the locale.
    public static func inUse(for locale: Locale) -> AppleVoice? { system(for: locale).map(AppleVoice.init) }

    static func system(for locale: Locale) -> AVSpeechSynthesisVoice? {
        let language = locale.identifier(.bcp47)
        return first(of: AVSpeechSynthesisVoice.speechVoices().map(AppleVoice.init), language: language,
                     usual: AVSpeechSynthesisVoice(language: language).map(AppleVoice.init)) { AVSpeechSynthesisVoice(identifier: $0) }
    }

    /// The best voice that `find` still knows: one can be removed since the list was read.
    static func first<Found>(of voices: [AppleVoice], language: String, usual: AppleVoice?, find: (String) -> Found?) -> Found? {
        var voices = voices
        if let usual, !voices.contains(where: { $0.identifier == usual.identifier }) { voices.append(usual) }
        while let best = best(of: voices, language: language, usual: usual?.identifier) {
            if let found = find(best.identifier) { return found }
            voices.removeAll { $0.identifier == best.identifier }
        }
        return nil
    }

    static func best(of voices: [AppleVoice], language: String, usual: String?) -> AppleVoice? {
        let wanted = Speech(language)
        let usualPlace = voices.first { $0.identifier == usual }.map { Speech($0.language).place }
        /// The smaller the better, the first number that differs decides.
        func rank(_ voice: AppleVoice) -> [Int] {
            let place = Speech(voice.language).place
            return [place == wanted.place ? 0 : 1, -voice.quality.rawValue, place == usualPlace ? 0 : 1, voice.identifier == usual ? 0 : 1]
        }
        return voices.filter {
            !$0.isSpecial && $0.identifier.hasPrefix("com.apple.") && Speech($0.language).canStandIn(for: wanted)
        }.min { a, b in
            let first = rank(a), second = rank(b)
            return first == second ? a.identifier < b.identifier : first.lexicographicallyPrecedes(second)
        }
    }

    /// Why: a voice of another region has another accent, but one of another language or script would be wrong.
    /// What: a language tag in parts, with the script and the region that it leaves out, such as Hans for zh-CN.
    private struct Speech {
        let code: String?, script: String?
        /// The region. A tag with more than that, such as Scottish English, is a place of its own.
        let place: String

        init(_ tag: String) {
            let full = Locale.Language(identifier: Locale.Language(identifier: tag).maximalIdentifier)
            code = full.languageCode?.identifier
            script = full.script?.identifier
            // Without the script, which has four letters.
            let parts = tag.split(separator: "-").filter { $0.count != 4 }
            let isPlain = parts.count <= 2 && parts.dropFirst().allSatisfy { $0.count <= 3 }
            place = (isPlain ? full.region?.identifier : nil) ?? tag.lowercased()
        }

        /// The regions of Chinese speak languages of their own, so none stands in for another.
        func canStandIn(for wanted: Speech) -> Bool {
            code == wanted.code && script == wanted.script && (place == wanted.place || code != "zh")
        }
    }
}
