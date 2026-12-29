import CoreServices
import Foundation
import Security

extension EventFacts {
    /// Only attributes, which macOS writes. What the sender wrote are parameters.
    init(_ event: NSAppleEventDescriptor) { self.init { event.attributeDescriptor(forKeyword: $0) } }

    init(attribute: (AEKeyword) -> NSAppleEventDescriptor?) {
        token = attribute(fourCharacters("tokn"))?.data
        actualToken = attribute(fourCharacters("acat"))?.data
        source = attribute(fourCharacters("esrc")).map { Int($0.int32Value) }
        user = attribute(fourCharacters("seid")).map { UInt32(bitPattern: $0.int32Value) }
    }
}

/// Why: a name or a process number in an event can be false; the token that macOS adds cannot.
/// What: from an event to the code that runs in its sender, and from there to the rule that this code fulfils. The running
/// code is tested, not only its file. It asks nobody, uses no network and stores nothing.
/// Test: `EventFactsTests`; with real programs `scripts/script-gate-check.sh`.
public enum CallerCheck {
    /// Nil when the caller cannot be identified.
    public static func identity(of event: NSAppleEventDescriptor?) -> CallerIdentity? {
        guard let event else { return nil }
        return EventFacts(event).trustedToken(me: geteuid()).flatMap { identity(ofToken: $0) }
    }

    /// `token` is an `audit_token_t`. Nil also when that process has ended.
    public static func identity(ofToken token: Data) -> CallerIdentity? {
        // kSecCSNoNetworkAccess
        let quiet = SecCSFlags(rawValue: 1 << 29)
        var guest: SecCode?
        guard SecCodeCopyGuestWithAttributes(nil, [kSecGuestAttributeAudit: token] as CFDictionary, [], &guest) == errSecSuccess,
              let code = guest, SecCodeCheckValidity(code, quiet, nil) == errSecSuccess else { return nil }
        var file: SecStaticCode?
        guard SecCodeCopyStaticCode(code, [], &file) == errSecSuccess, let file else { return nil }
        var found: CFDictionary?
        guard SecCodeCopySigningInformation(file, SecCSFlags(rawValue: kSecCSSigningInformation), &found) == errSecSuccess,
              let info = found as? [String: Any] else { return nil }
        let flags = (info[kSecCodeInfoFlags as String] as? NSNumber)?.uint32Value ?? 0
        let facts = CodeFacts(identifier: info[kSecCodeInfoIdentifier as String] as? String,
                              team: info[kSecCodeInfoTeamIdentifier as String] as? String,
                              hash: info[kSecCodeInfoUnique as String] as? Data,
                              isAdHoc: flags & SecCodeSignatureFlags.adhoc.rawValue != 0)
        // The facts come from the file, which can be another one by now. The rule is tested on the code that runs.
        return CallerIdentity.of(facts) { rule in
            var requirement: SecRequirement?
            guard SecRequirementCreateWithString(rule as CFString, [], &requirement) == errSecSuccess, let requirement else { return false }
            return SecCodeCheckValidity(code, quiet, requirement) == errSecSuccess
        }
    }
}

/// Such as "tokn", as one number.
public func fourCharacters(_ text: StaticString) -> FourCharCode {
    text.withUTF8Buffer { $0.reduce(0) { $0 << 8 | FourCharCode($1) } }
}
