/// Why: the sidebar, the View menu and the saved choice must agree about the modes of Full.
/// What: the modes in their order, with the name, the symbol and the number of the Command key. Conversation and Meeting stand
/// under the heading "Beta". A raw value is what the settings hold.
/// Test: `FullSectionTests`
public enum FullSection: String, CaseIterable, Sendable {
    case dictation, file, history, words, conversation, meeting

    public var name: String {
        switch self {
        case .dictation: "Voice Typing"
        case .file: "Sound File"
        case .history: "History"
        case .words: "Words"
        case .conversation: "Conversation"
        case .meeting: "Meeting"
        }
    }

    /// An SF Symbol.
    public var symbol: String {
        switch self {
        case .dictation: "mic"
        case .file: "waveform"
        case .history: "clock"
        case .words: "character.book.closed"
        case .conversation: "bubble.left.and.bubble.right"
        case .meeting: "person.2"
        }
    }

    /// The tester that the mode shows, for the modes under the heading "Beta".
    public var tester: BetaTester? {
        switch self {
        case .conversation: .conversation
        case .meeting: .meeting
        case .dictation, .file, .history, .words: nil
        }
    }

    public static let betaName = "Beta"
    public static let finished = allCases.filter { $0.tester == nil }
    public static let beta = allCases.filter { $0.tester != nil }

    /// With Command, from 1 to 6.
    public var key: String { String((Self.allCases.firstIndex(of: self) ?? 0) + 1) }

    /// The next one in the list, as with an arrow key. It stops at both ends.
    public func moved(by steps: Int) -> FullSection {
        let all = Self.allCases, place = (all.firstIndex(of: self) ?? 0) + steps
        return all[min(max(place, 0), all.count - 1)]
    }

    /// `beta` was one part with both testers, and Conversation was shown first. An unknown value is Voice Typing.
    public static func saved(_ value: String?) -> FullSection {
        value == "beta" ? .conversation : value.flatMap(FullSection.init) ?? .dictation
    }
}
