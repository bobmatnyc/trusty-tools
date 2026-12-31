import Foundation

/// Why: #14855: a spoken "yes" and a spoken decline are held in the same places and in the same way.
/// What: true for a turn that the apps do not send.
/// Test: `HeldTurnTests`, `aSpokenDeclineIsNotSent`
enum HeldTurn {
    static func matches(_ text: String) -> Bool { SpokenApproval.matches(text) || SpokenDecline.matches(text) }
}

/// Why: spoken approval is off. Actions are approved in Trusty Assistants or on the Mac.
/// What: true for a turn that is "yes", or "yes" and one more word, in any case and with "." or "!" at the end.
/// The app does not send such a turn.
/// #14811: for a turn without a mark this is the only guard. It holds every text that `is_yes` in
/// crates/trusty-assistants/src/ask/owner_turns.rs takes as an approval; change both together.
/// Keep it also for turns that are marked as spoken: an older chat server drops the mark, and another client
/// can open the turn before it is cancelled. Then the assistant would take a spoken "yes" for a typed one.
/// Test: `SpokenApprovalTests`, `theAppHoldsEveryYesOfTheServer` of Trusty Voice for the Mac
enum SpokenApproval {
    static func matches(_ text: String) -> Bool {
        var scalars = text.lowercased().unicodeScalars[...]
        func isEdge(_ scalar: Unicode.Scalar) -> Bool { scalar.properties.isWhitespace || scalar == "." || scalar == "!" }
        while let last = scalars.last, isEdge(last) { scalars.removeLast() }
        let words = scalars.split { $0.properties.isWhitespace }
        return (1...2).contains(words.count) && words[0].elementsEqual("yes".unicodeScalars)
    }
}

/// Why: #14811: a decline changes something too: the server ends the proposal and refuses to approve it later.
/// What: true for "decline", "cancel" or "no" and one more word that looks like the key of a proposal. These are the forms of
/// `reply_key` in crates/trusty-assistants/src/handoff/decline.rs; change both together. The server makes `pa-` with ten hex
/// digits or a UUID, and an assistant can choose a key of its own, such as `fix-login`. So a word with a digit, a hyphen or
/// another sign counts as a key, and a word of letters only does not: "no thanks" and "cancel that" are sent.
/// Not held: a key of letters only that an assistant chose. The server then declines, which runs nothing.
/// Test: `HeldTurnTests`; `theAppHoldsEveryDeclineOfTheServer`, `anOrdinaryNoIsSent` of Trusty Voice for the Mac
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
