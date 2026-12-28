import CryptoKit
import Foundation

/// Why: the gateway session lapses within the hour and the Face ID window lasts up to 12 hours, so
/// the phone renews its handle without a prompt, never past the window (#13125 B-1, A-3).
/// What: one renewal per stale handle, shared by every request that saw its 401. It gets a challenge
/// and posts a `ta-mobile-renew-v1` proof over the old handle to /mobile/renew. A 401 there means that
/// the gateway does not know the handle (it restarted, or an earlier reply was lost), so it tries one
/// `open` instead. Every proof signs through the window, so after the cap, the away time or a lock
/// nothing is signed. False: the gateway or the window declined, or the reply is unreadable; the gate
/// then locks. A busy or unreachable gateway throws: the request fails, and the window stays as it was.
/// Test: `testUnauthorizedRenewsOnceAndRetriesWithNewHandle`, `testUnknownHandleOpensOnce`,
/// `testUnreadableOrDeclinedRenewalLocks`, `testBusyGatewayFailsTheRequestAndExtendsNothing`,
/// `testRenewalThatEndsAfterTheCapIsNotUsed`.
actor PhoneRenewal {
    static let renewDomain = "ta-mobile-renew-v1"
    static let openDomain = "ta-mobile-session-v1"

    private let key: PhoneSigningKey
    private let publicKey: String
    private let identity: String
    private let origin: URL
    private let authority: SignInAuthority
    private weak var session: NativeSession?
    private var running: Task<Bool, any Error>?

    init(key: PhoneSigningKey, publicKey: String, identity: String, origin: URL, authority: SignInAuthority,
         session: NativeSession) {
        self.key = key
        self.publicKey = publicKey
        self.identity = identity
        self.origin = origin
        self.authority = authority
        self.session = session
    }

    func renew(failed: String) async throws -> Bool {
        guard let session, authority.isOpen else { return false }
        // Another request already renewed past this handle; the retry signs with the new one.
        if session.challenge != failed { return true }
        if let running { return try await running.value }
        // A task of its own: the caller that started it can be cancelled while others wait.
        let task = Task { try await self.replace(failed, in: session) }
        running = task
        defer { running = nil }
        return try await task.value
    }

    private func replace(_ old: String, in session: NativeSession) async throws -> Bool {
        do {
            var (code, reply) = try await exchange(session.transport, "renew", lines: [Self.renewDomain, old], extra: ["session": old])
            if code == 401 {
                (code, reply) = try await exchange(session.transport, "session", lines: [Self.openDomain], extra: [:])
            }
            guard code == 200, let handle = reply["session"], Self.isHandle(handle), reply["identity"] == identity,
                  authority.check() == nil else { return false } // The window can end while the reply is on its way.
            session.adopt(handle)
            return true
        } catch is SignInExpiry {
            return false
        }
    }

    /// Challenge, then a proof over `lines + [challenge, key]` posted to `path`. Returns 200, 401 or 403.
    private func exchange(_ client: SessionTransport, _ path: String, lines: [String],
                          extra: [String: String]) async throws -> (Int, [String: String]) {
        let (code, reply) = try await Self.settled(client, origin, "challenge", ["key": publicKey])
        guard code == 200, let challenge = reply["challenge"], Self.isHandle(challenge) else { return (403, [:]) }
        let text = (lines + [challenge, publicKey]).joined(separator: "\n")
        let proof = try authority.signing { try key.signature(for: Data(text.utf8)) }.derRepresentation.base64EncodedString()
        let fields = extra.merging(["key": publicKey, "challenge": challenge, "proof": proof]) { $1 }
        return try await Self.settled(client, origin, path, fields)
    }

    /// A status that says nothing about the sign-in, such as 429 or 503, throws.
    private static func settled(_ client: SessionTransport, _ origin: URL, _ path: String,
                                _ fields: [String: String]) async throws -> (Int, [String: String]) {
        let (code, reply) = try await post(client, origin: origin, path: path, fields: fields)
        guard [200, 401, 403].contains(code) else { throw ChatError("The Mac could not renew this session. Try again.") }
        return (code, reply)
    }

    /// One POST to the gateway's /mobile routes; the status is returned, not thrown.
    static func post(_ client: SessionTransport, origin: URL, path: String,
                     fields: [String: String]) async throws -> (Int, [String: String]) {
        var request = URLRequest(url: origin.appending(path: "mobile/" + path), timeoutInterval: 12)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONEncoder().encode(fields)
        let (data, response) = try await client.data(for: request)
        guard let http = response as? HTTPURLResponse else { throw ChatError("Unexpected reply from the Mac.") }
        return (http.statusCode, (try? JSONDecoder().decode([String: String].self, from: data)) ?? [:])
    }

    static func isHandle(_ value: String) -> Bool {
        value.utf8.count == 64 && value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }
}
