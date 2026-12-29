import Foundation

// `MobilePairing.swift`, `RequestSigning.swift` and `SignInWindow.swift` of Trusty Assistants are compiled into this
// app (project.yml). They need the three types below, which that app declares in files that bring its whole chat
// along. Each repeats only what those files use: `NativeSession` from PhoneSession.swift, `ChatError` from
// ChatAPI.swift, `ConversationCache` from ConversationCache.swift.

/// One signed session with the Mac. `RequestSigning.swift` adds `signed(_:)`, which asks `authority` before each
/// signature.
final class NativeSession: Sendable {
    let signer: PhoneSigningKey
    let mobileSession = true
    let challenge: String
    let base: URL
    let transport: SessionTransport
    /// The sign-in window. It has no default value: each session needs the one of its own Face ID.
    let authority: SignInAuthority

    init(key: PhoneSigningKey, base: URL, challenge: String, authority: SignInAuthority, configuration: URLSessionConfiguration) {
        signer = key
        self.base = base
        self.challenge = challenge
        self.authority = authority
        transport = SessionTransport(configuration: configuration)
    }

    /// Nothing is signed or sent from here on, and an open answer ends.
    /// Test: `aClosedSessionSignsNothing`
    func close() {
        authority.end()
        transport.invalidateAndCancel()
    }
}

struct ChatError: LocalizedError {
    let errorDescription: String?
    init(_ message: String) { errorDescription = message }
}

/// For `SignInRecord` in SignInWindow.swift, which this app does not use: it saves no conversation with the assistant.
enum ConversationCache {
    static func discardTranscripts(root: URL) { preconditionFailure("This app has no saved conversations.") }
}
