import Foundation

/// Why: spoken approval is off. Actions are approved in Trusty Assistants or on the Mac.
/// What: true for a turn that is "yes", or "yes" and one more word, in any case and with "." or "!" at the end.
/// The app does not send such a turn.
/// Test: `SpokenApprovalTests`
enum SpokenApproval {
    static func matches(_ text: String) -> Bool {
        var scalars = text.lowercased().unicodeScalars[...]
        func isEdge(_ scalar: Unicode.Scalar) -> Bool { scalar.properties.isWhitespace || scalar == "." || scalar == "!" }
        while let last = scalars.last, isEdge(last) { scalars.removeLast() }
        let words = scalars.split { $0.properties.isWhitespace }
        return (1...2).contains(words.count) && words[0].elementsEqual("yes".unicodeScalars)
    }
}
