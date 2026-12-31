import Foundation

/// Why: #14811: a decline changes something too: the server ends the proposal and refuses to approve it later.
/// What: true for "decline", "cancel" or "no" and one more word that looks like the key of a proposal. These are the forms of
/// `reply_key` in crates/trusty-assistants/src/handoff/decline.rs; change both together. The server makes `pa-` with ten hex
/// digits or a UUID, and an assistant can choose a key of its own, such as `fix-login`. So a word with a digit, a hyphen or
/// another sign counts as a key, and a word of letters only does not: "no thanks" and "cancel that" are sent.
/// Not held: a key of letters only that an assistant chose. The server then declines, which runs nothing.
/// Test: `theAppHoldsEveryDeclineOfTheServer`, `anOrdinaryNoIsSent`
enum SpokenDecline {
    private static let verbs = ["decline", "cancel", "no"]

    static func matches(_ text: String) -> Bool {
        let words = text.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
        // The server takes a "." or "!" also after a space.
        guard let end = words.lastIndex(where: { word in word.contains { $0 != "." && $0 != "!" } }), end == 1, verbs.contains(words[0]) else { return false }
        let key = words[1].trimmingCharacters(in: CharacterSet(charactersIn: ".,!?;:…"))
        return key.contains { !$0.isLetter && !"'’".contains($0) }
    }
}
