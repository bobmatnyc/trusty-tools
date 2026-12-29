import Foundation
import Speech

/// Why: `Locale.current` is the language of the app's own texts, which is always English here. The user
/// speaks the language that the device is set to.
/// What: the recognizer's locale for the user's first language: the same region when Apple supports it,
/// else the usual region of that language. Without support for the language it stays the user's own, so
/// the start fails with a message and never listens in another language.
/// Test: `SpeechLanguageTests`
enum SpeechLanguage {
    static func current() -> Locale {
        choose(preferred: Locale.preferredLanguages, supported: SFSpeechRecognizer.supportedLocales())
    }

    static func choose(preferred: [String], supported: Set<Locale>) -> Locale {
        guard let first = preferred.first else { return .current }
        let wanted = Locale(identifier: first), full = complete(wanted)
        let same = supported.filter {
            complete($0).languageCode == full.languageCode && complete($0).script == full.script
        }.sorted { $0.identifier < $1.identifier }
        let usual = Locale.Language(identifier: Locale.Language(
            components: .init(languageCode: full.languageCode, script: full.script)).maximalIdentifier).region
        return same.first { complete($0).region == full.region }
            ?? same.first { complete($0).region == usual }
            ?? same.first ?? wanted
    }

    /// With the script and region that the identifier leaves out, such as Hans for zh-CN.
    private static func complete(_ locale: Locale) -> Locale.Language {
        Locale.Language(identifier: locale.language.maximalIdentifier)
    }

    static func name(of locale: Locale) -> String {
        Locale.current.localizedString(forIdentifier: locale.identifier) ?? locale.identifier
    }
}
