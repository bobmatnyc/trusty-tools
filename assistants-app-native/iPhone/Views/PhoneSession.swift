import SwiftUI
import CryptoKit
import LocalAuthentication
import UIKit
import os

final class NativeSession: Sendable {
    let signer: PhoneSigningKey
    let mobileSession: Bool
    let base: URL
    let transport: SessionTransport
    /// The sign-in window that every signature checks (#13125).
    let authority: SignInAuthority
    private let handle: OSAllocatedUnfairLock<String>

    /// The gateway session handle current now; a renewal replaces it.
    var challenge: String { handle.withLock { $0 } }

    init(key: PhoneSigningKey, base: URL, challenge: String, mobile: Bool = false, configuration: URLSessionConfiguration = .ephemeral,
         authority: SignInAuthority = SignInAuthority()) {
        signer = key
        mobileSession = mobile
        handle = OSAllocatedUnfairLock(initialState: challenge)
        self.authority = authority
        self.base = base
        let config = configuration
        config.httpShouldSetCookies = false
        config.urlCredentialStorage = nil
        transport = SessionTransport(configuration: config)
    }

    func adopt(_ next: String) { handle.withLock { $0 = next } }

    /// Each request renews a handle near its end, and a 401 renews once; `refuse` runs when that renewal is
    /// declined or its retry fails.
    func enableRenewal(_ renewal: PhoneRenewal, refuse: @escaping @Sendable () -> Void) {
        transport.recover(with: .init(
            fresh: { await renewal.keepFresh() },
            handle: { [weak self] in self?.challenge },
            resign: { [weak self] request in
                guard let self else { throw SignInExpiry.locked }
                return try self.signed(request)
            },
            renew: { try await renewal.renew(failed: $0) },
            refuse: refuse))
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
    private let clock: SignInClock
    /// Whether the device lets this app read protected data, so it is not locked.
    private let deviceUnlocked: @MainActor () -> Bool
    /// The window that the last Face ID opened; nil while locked (#13125).
    private(set) var authority: SignInAuthority?
    /// The time of the last Face ID; it outlives the window.
    private let record: SignInRecord
    /// The app was in the background, or the device was locked, since the last return.
    private var away = false

    init(picture: AvatarPicture = AvatarPicture(), loadPair: @escaping () throws -> PairedMac? = PairedMac.load,
         authorize: @escaping @MainActor (LAContext) async throws -> Void = PhoneGate.authenticate,
         handshakeConfiguration: @escaping () -> URLSessionConfiguration = { .ephemeral }, clock: SignInClock = .live,
         deviceUnlocked: @escaping @MainActor () -> Bool = { UIApplication.shared.isProtectedDataAvailable }) {
        self.clock = clock
        record = SignInRecord(clock: clock)
        self.deviceUnlocked = deviceUnlocked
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

    /// #13703: unsent words and files outlive a lock. Memory only.
    private var draftBox = DraftBox()
    /// The public key of the pairing that `draftBox` belongs to; another pairing starts with an empty box.
    private var draftOwner: String?
    private(set) var session: NativeSession?
    /// Whether the unlocked key or its LAContext is still held; for tests (#13125).
    var holdsKey: Bool { unlockedKey != nil || context != nil }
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
                    let session = NativeSession(key: .simulator(key), base: URL(string: "http://127.0.0.1:\(grant.port)/api")!, challenge: grant.challenge,
                                                authority: begin())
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
        attemptedAutomaticUnlock = true // A cancelled prompt is not repeated when the app is active again.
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
                if localCache == nil && store == nil {
                    auth.invalidate(); context = nil; unlockedKey = nil
                    authority?.end(); authority = nil
                }
            }
        }
        func post(_ path: String, at origin: URL, fields: [String: String]) async throws -> (Int, [String: String]) {
            guard generation == attempt else { throw CancellationError() }
            let (code, payload) = try await PhoneRenewal.post(client, origin: origin, path: path, fields: fields)
            guard generation == attempt else { throw CancellationError() }
            guard (200..<300).contains(code) else {
                if code == 401 || code == 403 {
                    throw ChatError("The Mac declined this request. If access was revoked, pair again on your Mac.")
                }
                throw ChatError(payload["error"] ?? "Pairing request failed (HTTP \(code)).")
            }
            return (code, payload)
        }
        do {
            if unlockedKey == nil {
                try await authorize(auth)
                guard generation == attempt else { return }
                _ = begin() // #13125: the cap counts from this Face ID; nothing else stamps it.
            }
            guard generation == attempt else { return }
            // #13125: "Reconnect" with the held key works only inside its window.
            guard let window = authority else { throw SignInExpiry.locked }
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
                let signature = try window.signing { try key.signature(for: challenge) }
                guard let bytes = Data(base64Encoded: record.publicKey),
                      try P256.Signing.PublicKey(x963Representation: bytes).isValidSignature(signature, for: challenge)
                else { throw ChatError("This device’s signing key no longer matches its pairing.") }
                paired = record
                unlockedKey = key
                localCache = ConversationCache(identity: record.origin.absoluteString + "/" + identity)
            }
            status = "Connecting to your Mac…"
            let asked = window.uptime // The gateway starts the handle's hour later than this.
            let (_, challengeReply) = try await post("challenge", at: record.origin, fields: ["key": record.publicKey])
            guard let challenge = challengeReply["challenge"], PhoneRenewal.isHandle(challenge) else { throw ChatError("Invalid challenge from the Mac.") }
            let proofText = [PhoneRenewal.openDomain, challenge, record.publicKey].joined(separator: "\n")
            let proof = try window.signing { try key.signature(for: Data(proofText.utf8)) }.derRepresentation.base64EncodedString()
            let (_, response) = try await post("session", at: record.origin, fields: ["key": record.publicKey, "challenge": challenge, "proof": proof])
            guard let sessionID = response["session"], PhoneRenewal.isHandle(sessionID),
                  response["identity"] == identity else { throw ChatError("The Mac’s session identity changed.") }
            let connected = NativeSession(key: key, base: record.origin.appending(path: "api"), challenge: sessionID, mobile: true,
                                          configuration: handshakeConfiguration(), authority: window)
            let renewal = PhoneRenewal(key: key, publicKey: record.publicKey, identity: identity, origin: record.origin,
                                       authority: window, session: connected, asked: asked)
            connected.enableRenewal(renewal) { [weak self] in
                Task { @MainActor [weak self] in self?.expire(.refused, from: window) }
            }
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

    /// Opens the Face ID window, notes its time, and sends its end to `expire`.
    private func begin() -> SignInAuthority {
        authority?.end()
        record.signedIn()
        let window = SignInAuthority(clock: clock)
        window.onExpiry { [weak self] reason in
            Task { @MainActor [weak self] in self?.expire(reason, from: window) }
        }
        authority = window
        return window
    }

    func forget() {
        lock()
        draftBox = DraftBox()
        do { try PairedMac.forget(); paired = nil }
        catch { issue = error.localizedDescription }
        do { try ConversationCache.removeUnsent() } catch { issue = error.localizedDescription }
        do { try picture.remove() } catch { issue = error.localizedDescription }
    }

    /// Why: a short trip away must not end a running turn or ask for Face ID; five minutes away must (#13125).
    /// What: an open window only gets the time of leaving. The check at the return, or before the next signature,
    /// decides. A gate without a window locks and unlocks with Face ID at the return.
    /// Test: `testGraceSurvivesQuickBackground`, `testAwayLockAfterFiveMinutesWithNoTimer`.
    func enteredBackground() {
        checkExpiry() // First, so an ended window still counts as the cap.
        guard let authority else { return drop() }
        away = true
        authority.enteredBackground()
    }

    /// Checks before anything is shown. A return in time reads the thread again: its stream may have ended meanwhile.
    /// The app is no longer away here, so a device that still looks locked drops the session.
    func becameActive() {
        if authority != nil, !deviceUnlocked() { return drop() }
        checkExpiry()
        guard let authority, authority.becameActive() == nil, away else { return }
        away = false
        session?.transport.resume()
        store?.reread()
    }

    /// Why: a device lock with the app open follows the five-minute rule of the background; the unlock of the
    /// device counts, also with the passcode (#13125).
    /// What: stamps the away time unless it runs already, refuses every signature, and ends and refuses every
    /// request until `becameActive`. A lock during a sign-in or a pairing drops everything.
    /// Test: `testADeviceLockKeepsTheSignInForFiveMinutes`, `testNothingIsSignedOrSentWhileTheDeviceIsLocked`,
    /// `testALockDuringASignInOrAPairingDropsEverything`.
    func deviceLocked() {
        guard let authority, !opening else { return drop() }
        if let reason = authority.check() { return expire(reason, from: authority) }
        away = true
        authority.deviceLocked()
        session?.transport.pause()
    }

    /// Locks the app; the next activation asks for Face ID.
    private func drop() {
        lock()
        attemptedAutomaticUnlock = false
    }

    /// Why: a reply can stream for longer than its handle lives while the owner only watches (#13125 B-1).
    /// What: the timer of the view calls it. It checks the window; while the app is in front and a turn runs, a
    /// handle near its end is renewed. With no running turn this timer renews nothing, but every request does, also
    /// the 15-second poll of `monitorRequests` while a conversation is shown.
    /// Test: `testRunningStreamGoesOnThroughARenewal`.
    func tick() async {
        checkExpiry()
        guard !away, let store, !store.busy.isEmpty, let session else { return }
        await session.transport.keepFresh()
    }

    /// The start, the timer and the return to the app call it; every signature checks on its own. With no window
    /// it deletes saved conversations whose sign-in is too old. A device that looks locked is a device lock while the
    /// app is away with a time stamp; at any other time it drops the session.
    /// Test: `testConversationsGoTwelveHoursAfterASignInThatAnEarlierLockEnded`, `testAnUnknownLockStateDropsEverything`.
    func checkExpiry() {
        guard let authority else { return record.discardIfStale() }
        guard deviceUnlocked() else { return authority.isAway ? deviceLocked() : drop() }
        if let reason = authority.check() { expire(reason, from: authority) }
    }

    /// Why: a closed window must drop the key, not only hide the views (#13125 B-3.4).
    /// What: locks the gate that the window belongs to. At the cap, or with the clock set back, the saved conversations go too. The first
    /// reason of the window counts. The next activation asks for Face ID.
    /// Test: `testCapLocksAndDropsEverything`, `testCapDeletesTranscriptKeyAndKeepsTheOwnersWords`.
    private func expire(_ reported: SignInExpiry, from window: SignInAuthority) {
        guard authority === window else { return }
        let reason = window.check() ?? reported
        if reason.endsSaved { record.discard() }
        lock()
        attemptedAutomaticUnlock = false
        issue = reason.message
    }

    func lock() {
        authority?.end()
        authority = nil
        away = false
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
