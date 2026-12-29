import Foundation

/// What macOS says about the sender of an event. Nothing here comes from the sender's own words.
struct EventFacts: Equatable, Sendable {
    /// `kAELocalProcess`: another process on this Mac.
    static let localProcess = 3
    static let tokenBytes = 32

    var token: Data?
    /// Set by macOS when one process sends for another.
    var actualToken: Data?
    var source: Int?
    var user: UInt32?

    /// The token of the one process that sent the event, or nil when that is not certain.
    func trustedToken(me: UInt32) -> Data? {
        guard let token, token.count == Self.tokenBytes, source == Self.localProcess else { return nil }
        guard actualToken == nil || actualToken == token else { return nil }
        // The second number of a token is the user (`audit_token_to_euid`).
        let owner = token.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 4, as: UInt32.self) }
        return owner == me && (user == nil || user == me) ? token : nil
    }
}

/// What the signature of the running code says about itself. Only a rule that the code then fulfils makes it true.
struct CodeFacts: Equatable, Sendable {
    var identifier: String?
    var team: String?
    var hash: Data?
    var isAdHoc: Bool
}

/// Why: consent must belong to one program, and no other may get it by using its name.
/// What: the first rule that fits the running code. This app writes the rule itself; the one that the caller brings along
/// is not used. Nil: the caller cannot be identified.
/// Test: `CallerIdentityTests`
public enum CallerIdentity: Equatable, Sendable {
    case apple(identifier: String)
    case developer(identifier: String, team: String)
    /// Exactly this code. A rebuilt program is another caller.
    case adHoc(hash: String)

    /// In the language of code requirements.
    public var rule: String {
        switch self {
        case .apple(let identifier): "anchor apple and identifier \"\(identifier)\""
        case .developer(let identifier, let team):
            "anchor apple generic and certificate leaf[subject.OU] = \"\(team)\" and identifier \"\(identifier)\""
        case .adHoc(let hash): "cdhash H\"\(hash)\""
        }
    }

    /// `fulfils` tests a rule on the running code.
    static func of(_ code: CodeFacts, fulfils: (String) -> Bool) -> CallerIdentity? {
        if code.isAdHoc {
            // It can call itself anything, so its name does not count.
            guard let hash = code.hash, hash.count == 20 else { return nil }
            return checked(.adHoc(hash: hash.map { String(format: "%02x", $0) }.joined()), fulfils)
        }
        guard let identifier = code.identifier, isPlain(identifier) else { return nil }
        if let apple = checked(.apple(identifier: identifier), fulfils) { return apple }
        guard let team = code.team, team.utf8.count == 10, isPlain(team) else { return nil }
        return checked(.developer(identifier: identifier, team: team), fulfils)
    }

    private static func checked(_ identity: CallerIdentity, _ fulfils: (String) -> Bool) -> CallerIdentity? {
        fulfils(identity.rule) ? identity : nil
    }

    /// Nothing that could end the quotation in a rule.
    private static func isPlain(_ text: String) -> Bool {
        !text.isEmpty && text.utf8.count <= 255 && text.utf8.allSatisfy {
            switch $0 {
            case UInt8(ascii: "a")...UInt8(ascii: "z"), UInt8(ascii: "A")...UInt8(ascii: "Z"), UInt8(ascii: "0")...UInt8(ascii: "9"),
                 UInt8(ascii: "."), UInt8(ascii: "-"), UInt8(ascii: "_"): true
            default: false
            }
        }
    }
}

/// The only answers of this build. Numbers and texts are fixed and tell nothing about the caller or this Mac.
public enum GateAnswer: Int, CaseIterable, Sendable {
    case notAllowed = 10_001, notIdentified = 10_003

    /// While the gate is not closed, nobody counts as identified.
    init(_ identity: CallerIdentity?, isClosed: Bool) { self = identity == nil || !isClosed ? .notIdentified : .notAllowed }

    public var line: String {
        switch self {
        case .notAllowed: "Trusty Voice does not transcribe for other programs yet."
        case .notIdentified: "Trusty Voice cannot tell which program is calling."
        }
    }
}
