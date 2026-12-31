import Foundation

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
