import SwiftUI
import CryptoKit
import LocalAuthentication

final class NativeSession: Sendable {
    let signer: PhoneSigningKey
    let mobileSession: Bool
    let challenge: String
    let base: URL
    let transport: SessionTransport

    init(key: PhoneSigningKey, base: URL, challenge: String, mobile: Bool = false, configuration: URLSessionConfiguration = .ephemeral) {
        signer = key
        mobileSession = mobile
        self.challenge = challenge
        self.base = base
        let config = configuration
        config.httpShouldSetCookies = false
        config.urlCredentialStorage = nil
        transport = SessionTransport(configuration: config)
    }
}

@MainActor @Observable final class PhoneGate {
    var store: ChatStore?
    var issue: String?
    private(set) var localCache: ConversationCache?
    let picture: AvatarPicture
    private var unlockedKey: PhoneSigningKey?
    private var attemptedAutomaticUnlock = false
    private let loadPair: () throws -> PairedMac?
    private let authorize: @MainActor (LAContext) async throws -> Void
    private let handshakeConfiguration: () -> URLSessionConfiguration

    init(picture: AvatarPicture = AvatarPicture(), loadPair: @escaping () throws -> PairedMac? = PairedMac.load,
         authorize: @escaping @MainActor (LAContext) async throws -> Void = PhoneGate.authenticate,
         handshakeConfiguration: @escaping () -> URLSessionConfiguration = { .ephemeral }) {
        self.picture = picture
        self.loadPair = loadPair
        self.authorize = authorize
        self.handshakeConfiguration = handshakeConfiguration
    }

    static func authenticate(_ context: LAContext) async throws {
        #if !targetEnvironment(simulator)
        guard try await context.evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics,
                localizedReason: "Unlock Trusty on this device.") else { throw ChatError("Biometric unlock was cancelled.") }
        #endif
    }

    /// #13703: unsent words and files outlive the lock that a move to the background causes. Memory only.
    private var draftBox = DraftBox()
    /// The public key of the pairing that `draftBox` belongs to; another pairing starts with an empty box.
    private var draftOwner: String?
    private var session: NativeSession?
    private(set) var opening = false
    var invitation: PairingInvitation?
    var status: String?
    private(set) var paired: PairedMac?
    private var context: LAContext?
    private var handshake: SessionTransport?
    #if targetEnvironment(simulator)
    var useSimulator = true
    #else
    let useSimulator = false
    #endif
    private var generation = UUID()
    private let folder = URL.applicationSupportDirectory.appending(path: "SimulatorPair")
    private struct Grant: Decodable { let key: String; let port: Int; let challenge: String; let identity: String? }

    func unlock() async {
        guard !attemptedAutomaticUnlock, localCache == nil, store == nil, !opening else { return }
        attemptedAutomaticUnlock = true
        do { paired = try loadPair() }
        catch { issue = error.localizedDescription; return }
        if paired != nil { await connect(); return }
        guard useSimulator, invitation == nil else { return }
        #if targetEnvironment(simulator)
        opening = true
        let attempt = generation
        defer { if generation == attempt { opening = false } }
        issue = nil
        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            let key = P256.Signing.PrivateKey()
            let publicKey = key.publicKey.x963Representation.base64EncodedString()
            try Data(publicKey.utf8).write(to: folder.appending(path: "request"), options: .atomic)
            for _ in 0..<900 {
                guard generation == attempt else { return }
                if let data = try? Data(contentsOf: folder.appending(path: "grant")),
                   let grant = try? JSONDecoder().decode(Grant.self, from: data), grant.key == publicKey,
                   (1...65535).contains(grant.port), grant.challenge.count == 64 {
                    let session = NativeSession(key: .simulator(key), base: URL(string: "http://127.0.0.1:\(grant.port)/api")!, challenge: grant.challenge)
                    self.session = session
                    store = ChatStore(api: ChatAPI(session: session), cache: grant.identity.map { ConversationCache(identity: $0) }, draftBox: draftBox)
                    store?.warmAfterUnlock()
                    return
                }
                try await Task.sleep(for: .milliseconds(200))
            }
            throw ChatError("The unlock request expired. Try again.")
        } catch { if generation == attempt { issue = error.localizedDescription } }
        #endif
    }

    func offer(_ link: URL) {
        do {
            let incoming = try PairingInvitation(link)
            if let current = invitation {
                guard current.id == incoming.id && current.origin == incoming.origin else {
                    throw ChatError("Finish or cancel the current pairing first.")
                }
                return
            }
            paired = try loadPair()
            guard paired == nil, store == nil else { throw ChatError("Forget the existing Mac before pairing this device again.") }
            lock()
            invitation = incoming
        } catch { issue = error.localizedDescription }
    }

    func connect(invite: PairingInvitation? = nil) async {
        guard !opening, store == nil else { return }
        opening = true
        let attempt = generation
        let auth = context ?? LAContext()
        context = auth
        let config = handshakeConfiguration()
        config.urlCredentialStorage = nil
        config.httpShouldSetCookies = false
        config.timeoutIntervalForRequest = 12
        let client = SessionTransport(configuration: config)
        handshake = client
        issue = nil
        defer {
            client.invalidateAndCancel()
            if generation == attempt {
                handshake = nil
                opening = false
                status = nil
                if localCache == nil && store == nil { auth.invalidate(); context = nil; unlockedKey = nil }
            }
        }
        func post(_ path: String, at origin: URL, fields: [String: String]) async throws -> (Int, [String: String]) {
            guard generation == attempt else { throw CancellationError() }
            var req = URLRequest(url: origin.appending(path: "mobile/" + path))
            req.httpMethod = "POST"
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
            req.httpBody = try JSONEncoder().encode(fields)
            let (data, response) = try await client.data(for: req)
            guard generation == attempt else { throw CancellationError() }
            guard let http = response as? HTTPURLResponse else { throw ChatError("Unexpected reply from the Mac.") }
            let payload = (try? JSONDecoder().decode([String: String].self, from: data)) ?? [:]
            guard (200..<300).contains(http.statusCode) else {
                if http.statusCode == 401 || http.statusCode == 403 {
                    throw ChatError("The Mac declined this request. If access was revoked, pair again on your Mac.")
                }
                throw ChatError(payload["error"] ?? "Pairing request failed (HTTP \(http.statusCode)).")
            }
            return (http.statusCode, payload)
        }
        do {
            if unlockedKey == nil { try await authorize(auth) }
            guard generation == attempt else { return }
            var record: PairedMac
            if unlockedKey != nil, let paired { record = paired }
            else if let existing = try loadPair() { record = existing }
            else if let invite {
                try ConversationCache.removeUnsent() // #14459: a new pairing gets no text of an earlier one.
                record = try PairedMac(invitation: invite, context: auth)
                try record.save()
                paired = record
            } else { throw ChatError("Scan the pairing code on your Mac.") }
            invitation = nil
            let key = try unlockedKey ?? record.unlock(context: auth)
            if let token = record.pendingToken {
                status = "Approve this device on your Mac…"
                let deadline = ContinuousClock.now + .seconds(180)
                while true {
                    let (code, payload) = try await post("enroll", at: record.origin, fields: ["token": token, "key": record.publicKey])
                    if code != 202 {
                        guard let identity = payload["identity"], !identity.isEmpty else { throw ChatError("Incomplete pairing reply.") }
                        record.identity = identity
                        record.pendingToken = nil
                        try record.save()
                        paired = record
                        break
                    }
                    guard ContinuousClock.now < deadline else { throw ChatError("Approval timed out. Unlock again to retry.") }
                    try await Task.sleep(for: .seconds(1))
                }
            }
            guard let identity = record.identity, !identity.isEmpty else { throw ChatError("The pairing is incomplete.") }
            if localCache == nil {
                // Using the enrolled key enforces biometryCurrentSet even while offline.
                let challenge = Data(("ta-local-unlock-v1/" + UUID().uuidString).utf8)
                let signature = try key.signature(for: challenge)
                guard let bytes = Data(base64Encoded: record.publicKey),
                      try P256.Signing.PublicKey(x963Representation: bytes).isValidSignature(signature, for: challenge)
                else { throw ChatError("This device’s signing key no longer matches its pairing.") }
                paired = record
                unlockedKey = key
                localCache = ConversationCache(identity: record.origin.absoluteString + "/" + identity)
            }
            status = "Connecting to your Mac…"
            let (_, challengeReply) = try await post("challenge", at: record.origin, fields: ["key": record.publicKey])
            guard let challenge = challengeReply["challenge"], Self.isChallenge(challenge) else { throw ChatError("Invalid challenge from the Mac.") }
            let proofText = ["ta-mobile-session-v1", challenge, record.publicKey].joined(separator: "\n")
            let proof = try key.signature(for: Data(proofText.utf8)).derRepresentation.base64EncodedString()
            let (_, response) = try await post("session", at: record.origin, fields: ["key": record.publicKey, "challenge": challenge, "proof": proof])
            guard let sessionID = response["session"], Self.isChallenge(sessionID),
                  response["identity"] == identity else { throw ChatError("The Mac’s session identity changed.") }
            let connected = NativeSession(key: key, base: record.origin.appending(path: "api"), challenge: sessionID, mobile: true, configuration: handshakeConfiguration())
            session = connected
            let api = ChatAPI(session: connected)
            guard generation == attempt else { return }
            if draftOwner != record.publicKey {
                if draftOwner != nil { try ConversationCache.removeUnsent() }
                draftBox = DraftBox()
                draftOwner = record.publicKey
            }
            store = ChatStore(api: api, cache: localCache, draftBox: draftBox)
            store?.warmAfterUnlock()
        } catch {
            if generation == attempt { session?.transport.invalidateAndCancel(); session = nil; issue = error.localizedDescription }
        }
    }

    private static func isChallenge(_ value: String) -> Bool {
        value.utf8.count == 64 && value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    func forget() {
        lock()
        draftBox = DraftBox()
        do { try PairedMac.forget(); paired = nil }
        catch { issue = error.localizedDescription }
        do { try ConversationCache.removeUnsent() } catch { issue = error.localizedDescription }
        do { try picture.remove() } catch { issue = error.localizedDescription }
    }

    func enteredBackground() {
        lock()
        attemptedAutomaticUnlock = false
    }

    func lock() {
        attemptedAutomaticUnlock = true
        unlockedKey = nil
        localCache = nil
        context?.invalidate()
        context = nil
        handshake?.invalidateAndCancel()
        handshake = nil
        status = nil
        issue = nil
        generation = UUID()
        opening = false
        try? FileManager.default.removeItem(at: folder.appending(path: "request"))
        session?.transport.invalidateAndCancel()
        session = nil
        store?.close()
        store = nil
    }
}
