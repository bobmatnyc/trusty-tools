import CryptoKit
import Foundation

/// Why: the gateway session ends after an hour and the Face ID window lasts up to 12 hours, so the phone
/// renews its handle without a prompt, never past the window (#13125 B-1, A-3). The gateway renews only a
/// live handle and keeps the sign-in time of the first one; an `open` starts its cap again. So the renewal
/// must come before the handle expires.
/// What: `keepFresh` runs before each request. From `renewAfter` on it gets a challenge and posts a
/// `ta-mobile-renew-v1` proof over the old handle to /mobile/renew. A failure changes nothing, because the old
/// handle is still good; the next try waits `pause`. `renew` is the fallback after a 401: a 401 to the renewal
/// means that the gateway does not know the handle (it expired unused, the gateway restarted, or an earlier
/// reply was lost), so it tries one `open`. Every proof signs through the window, so after the cap, the away
/// time or a lock nothing is signed, and while the app is away nothing is renewed. `renew` returns false when
/// the gateway or the window declined, or the reply is unreadable; the gate then locks. A busy or unreachable
/// gateway throws: the request fails, and the window stays as it was.
/// Test: `testHandleIsRenewedBeforeItExpires`, `testTwelveHoursOfUseNeedOneOpen`,
/// `testRunningStreamGoesOnThroughARenewal`, `testBusyEarlyRenewalKeepsTheValidHandle`,
/// `testUnusedHandleExpiresAndOpensInsideTheCapOnly`, `testNothingIsRenewedAfterTheKeyWasDropped`,
/// `testNothingIsRenewedWhileAway`, `testUnknownHandleOpensOnce`, `testUnreadableOrDeclinedRenewalLocks`,
/// `testBusyGatewayFailsTheRequestAndExtendsNothing`, `testRenewalThatEndsAfterTheCapIsNotUsed`.
actor PhoneRenewal {
    static let renewDomain = "ta-mobile-renew-v1"
    static let openDomain = "ta-mobile-session-v1"
    /// The gateway names no expiry in its reply. A handle lives 3600 s: `SESSION_LIFETIME` in
    /// NativeSession/mobile_sessions.py. Forty minutes leave 20 to spare. The gateway keeps two rows for a
    /// phone, so a stream runs on through one renewal and ends at the second: at least forty minutes later.
    static let renewAfter: TimeInterval = 40 * 60
    /// The wait after a failed early renewal.
    static let pause: TimeInterval = 60

    private let key: PhoneSigningKey
    private let publicKey: String
    private let identity: String
    private let origin: URL
    private let authority: SignInAuthority
    private weak var session: NativeSession?
    private var running: Task<Bool, any Error>?
    private var early: Task<Void, Never>?
    /// When the next early renewal may start, on the window's clock.
    private var due: TimeInterval

    /// `asked`: the window's `uptime` before the first handle was requested, so the handle is never older than it looks.
    init(key: PhoneSigningKey, publicKey: String, identity: String, origin: URL, authority: SignInAuthority,
         session: NativeSession, asked: TimeInterval) {
        self.key = key
        self.publicKey = publicKey
        self.identity = identity
        self.origin = origin
        self.authority = authority
        self.session = session
        due = asked + Self.renewAfter
    }

    func keepFresh() async {
        if let early { return await early.value }
        guard running == nil, let session, authority.uptime >= due, !authority.isAway, authority.check() == nil else { return }
        // A task of its own: the caller that started it can be cancelled while others wait.
        let task = Task { await self.refresh(session) }
        early = task
        await task.value
    }

    private func refresh(_ session: NativeSession) async {
        defer { early = nil }
        let old = session.challenge
        let asked = authority.uptime
        due = asked + Self.pause
        guard let (code, reply) = try? await exchange(session.transport, "renew", lines: [Self.renewDomain, old], extra: ["session": old]),
              code == 200 else { return }
        _ = accept(reply, asked: asked, in: session)
    }

    func renew(failed: String) async throws -> Bool {
        if let early { await early.value }
        guard let session, authority.check() == nil else { return false }
        // Another request already renewed past this handle; the retry signs with the new one.
        if session.challenge != failed { return true }
        guard !authority.isAway else { throw ChatError("Open Trusty to reach your Mac again.") }
        if let running { return try await running.value }
        let task = Task { try await self.replace(failed, in: session) }
        running = task
        defer { running = nil }
        return try await task.value
    }

    private func replace(_ old: String, in session: NativeSession) async throws -> Bool {
        do {
            let asked = authority.uptime
            var (code, reply) = try await exchange(session.transport, "renew", lines: [Self.renewDomain, old], extra: ["session": old])
            if code == 401 {
                (code, reply) = try await exchange(session.transport, "session", lines: [Self.openDomain], extra: [:])
            }
            return code == 200 && accept(reply, asked: asked, in: session)
        } catch is SignInExpiry {
            return false
        }
    }

    private func accept(_ reply: [String: String], asked: TimeInterval, in session: NativeSession) -> Bool {
        guard let handle = reply["session"], Self.isHandle(handle), reply["identity"] == identity,
              authority.check() == nil else { return false } // The window can end while the reply is on its way.
        session.adopt(handle)
        due = asked + Self.renewAfter
        return true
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
