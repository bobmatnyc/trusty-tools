import Foundation

/// Why: an app may wait for a spoken phrase before a conversation, and nothing said before it may count.
/// What: finds the phrase only at the start of what was said, whatever its capitals and punctuation. A phrase
/// inside a sentence is none. Give it to `VoiceConversation.start(waitingFor:)`.
/// Test: `WakePhraseTests`
public struct WakePhrase: Sendable, Equatable {
    /// How the user should say it.
    public let title: String
    /// Every accepted form, in lower case.
    public let forms: [String]

    /// "Hey Trusty" and the ways in which it is misheard. "hay" sounds the same as "hey"; "trustee" differs only
    /// in its stress; "trust e" and "trust ee" are that word cut in two. Trusty Assistants accepts the same
    /// forms (`PhoneVoiceTurn.address`). "hey trust" and "trusty" alone are left out: they start ordinary sentences.
    public static let heyTrusty = WakePhrase(title: "Hey Trusty", forms: [
        "hey trusty", "hey trustee", "hey trust e", "hey trust ee",
        "hay trusty", "hay trustee", "hay trust e", "hay trust ee"
    ])

    public init(title: String, forms: [String]) {
        self.title = title
        self.forms = forms.map { $0.lowercased() }
    }

    /// The words after the phrase, or nil when `text` does not start with it. A phrase said twice counts once.
    func remainder(of text: String) -> String? {
        let gap = #"[\s\p{P}]"#
        let choices = forms.map { form in
            form.split(separator: " ").map { NSRegularExpression.escapedPattern(for: String($0)) }.joined(separator: gap + "+")
        }.joined(separator: "|")
        // The last part keeps "trusty's" and "trusty2" from counting as "trusty".
        let pattern = "^\(gap)*(?:(?:\(choices))(?![\\p{L}\\p{N}]|['’]\\p{L})\(gap)*)+"
        guard !forms.isEmpty,
              let range = text.range(of: pattern, options: [.regularExpression, .caseInsensitive]) else { return nil }
        return text[range.upperBound...].trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// True when `text` is a form that is not finished, such as "hey".
    func mayBegin(with text: String) -> Bool {
        let words = HeardText(text: text).words
        return !words.isEmpty && forms.contains { form in
            let all = HeardText(text: form).words
            return words.count < all.count && all.starts(with: words)
        }
    }
}
