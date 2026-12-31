import CryptoKit
import Foundation
import LocalAuthentication
import Observation

/// Where the pairing is kept, so that tests need no Keychain.
struct PairingStore: Sendable {
    var load: @Sendable () throws -> PairedMac?
    var save: @Sendable (PairedMac) throws -> Void
    var forget: @Sendable () throws -> Void

    /// One item of this app, readable only while this device is unlocked, never in a backup of another device.
    static let keychain = PairingStore(load: { try PairedMac.load() }, save: { try $0.save() }, forget: { try PairedMac.forget() })
}

/// Why: whoever made a code could be the one who gets every turn, so the owner must see the address first.
/// What: a code that was read and not used yet. `address` is exactly what the app would contact: a code whose
/// address holds more than a plain host and port, such as a name before an @, is refused. Letters outside ASCII
/// show in their coded form, `xn--…`.
/// Test: `theAddressShownIsTheOneContacted`, `aCodeAloneDoesNothing`
struct PairingOffer: Equatable {
    let address: String
    fileprivate let invitation: PairingInvitation

    init(code: String) throws {
        guard let link = URL(string: code.trimmingCharacters(in: .whitespacesAndNewlines)),
              let invitation = try? PairingInvitation(link) else { throw LinkError.notAPairingCode }
        address = Self.address(of: invitation.origin)
        self.invitation = invitation
        let plain = "https://" + address
        guard address.wholeMatch(of: /[A-Za-z0-9.-]+(:[0-9]+)?/) != nil,
              [plain, plain + "/"].contains(invitation.origin.absoluteString) else { throw LinkError.notAPairingCode }
    }

    static func address(of origin: URL) -> String { (origin.host() ?? "") + (origin.port.map { ":\($0)" } ?? "") }

    static func == (one: Self, other: Self) -> Bool { one.address == other.address && one.invitation.id == other.invitation.id }
}

/// Why: the app talks to an assistant only through a Mac that the owner paired and unlocked.
/// What: pairs, unlocks and locks, and sends one turn at a time. The session is only in memory. A turn is posted
/// at most once: each failure from the post on is reported and never tried again. All turns go into one chat that
/// the app makes for itself; a new start of the app or a new pairing makes a new one.
/// It writes no log.
/// Test: `AssistantLinkTests`, `AssistantTurnTests`
@MainActor @Observable
final class AssistantLink {
    enum Phase: Equatable { case unpaired, locked, working(String), ready, revoked }

    private(set) var phase = Phase.unpaired
    /// Why the last step failed. It stays until the next step.
    private(set) var issue: LinkError?
    /// A code that waits for the owner's word. Nothing is stored or sent for it.
    private(set) var offer: PairingOffer?
    var isAsking: Bool { !asks.isEmpty }
    /// The turns that the assistant works on or that wait for their turn, the oldest first.
    private var asks: [Ask] = []
    private struct Ask { let id: UUID; let task: Task<String, any Error> }
    /// The Mac shows the same characters while this device waits for approval.
    private(set) var fingerprint: String?
    private(set) var host: String?

    @ObservationIgnored private let store: PairingStore
    @ObservationIgnored private let authorize: @MainActor (LAContext) async throws -> Void
    @ObservationIgnored private let configuration: () -> URLSessionConfiguration
    @ObservationIgnored private let pollPause: Duration
    @ObservationIgnored private let clock: SignInClock
    @ObservationIgnored private let surface: String
    @ObservationIgnored private var attempt = UUID()
    @ObservationIgnored private var context: LAContext?
    @ObservationIgnored private var handshake: SessionTransport?
    @ObservationIgnored private var session: NativeSession?
    @ObservationIgnored private var chat: VoiceChat?
    /// What the Mac's voice service can do, for this session. Whoever needs it calls `askVoiceOffer`.
    private(set) var voiceOffer = VoiceOffer.unknown
    @ObservationIgnored private var offerRequest: Task<Void, Never>?
    /// Only for tests: runs when a turn is ready to be posted.
    @ObservationIgnored var beforePost: @MainActor () -> Void = {}

    /// Reads the pairing. It opens no connection and asks for nothing.
    init(store: PairingStore = .keychain,
         authorize: @escaping @MainActor (LAContext) async throws -> Void = AssistantLink.confirmOwner,
         configuration: @escaping () -> URLSessionConfiguration = { .ephemeral },
         pollPause: Duration = .seconds(1),
         clock: SignInClock = .live,
         surface: String = "ios") {
        self.store = store
        self.authorize = authorize
        self.configuration = configuration
        self.pollPause = pollPause
        self.clock = clock
        self.surface = surface
        do { show(try store.load()) } catch {
            // Never act as if unpaired: there may be a pairing that cannot be read now.
            phase = .locked
            issue = .storage
        }
    }

    static func confirmOwner(_ context: LAContext) async throws {
        #if !targetEnvironment(simulator)
        guard try await context.evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics,
                                               localizedReason: "Connect to your paired Mac.") else { throw LinkError.unlockCancelled }
        #endif
    }

    // MARK: Pairing and session

    /// Takes the text of the QR code and only shows whose it is. `pair` goes on after the owner's word.
    func read(code: String) {
        if case .working = phase { return }
        offer = nil
        issue = nil
        do { offer = try PairingOffer(code: code) } catch { issue = .notAPairingCode }
    }

    func dropOffer() { offer = nil }

    /// Call it only when the owner has confirmed the address of `confirmed`. A pairing that was never approved
    /// gives way to the new one.
    func pair(with confirmed: PairingOffer) async {
        guard offer == confirmed else { return }
        offer = nil
        do {
            if let old = try store.load(), old.pendingToken == nil { return issue = .alreadyPaired }
        } catch { return issue = .storage }
        await open { [store] context in
            let mac = try PairedMac(invitation: confirmed.invitation, context: context)
            try store.save(mac)
            return mac
        }
    }

    func unlock() async {
        await open { [store] _ in
            guard let mac = try store.load() else { throw LinkError.codeRefused }
            return mac
        }
    }

    /// Ends the session. An assistant that works on a turn goes on, but its answer no longer arrives here.
    func lock() {
        attempt = UUID()
        context?.invalidate()
        context = nil
        handshake?.invalidateAndCancel()
        handshake = nil
        session?.close()
        session = nil
        // An update of the Mac's service ends every session, so an old answer never counts for the new service.
        voiceOffer = .unknown
        offerRequest = nil
        issue = nil
        offer = nil
        guard phase != .unpaired, phase != .revoked else { return }
        // Read again: a first pairing may have ended before it was saved.
        do { show(try store.load()) } catch { phase = .locked }
    }

    /// Removes the key, the address and the token from this device. The Mac keeps the device in its list.
    func unpair() {
        lock()
        do {
            try store.forget()
            chat = nil
            show(nil)
        } catch { issue = .storage }
    }

    private func show(_ mac: PairedMac?) {
        phase = mac == nil ? .unpaired : .locked
        fingerprint = mac?.pendingToken == nil ? nil : mac?.fingerprint
        host = mac.map { PairingOffer.address(of: $0.origin) }
    }

    private func open(_ record: (LAContext) throws -> PairedMac) async {
        if case .working = phase { return }
        guard session == nil else { return }
        let attempt = UUID()
        self.attempt = attempt
        let context = LAContext()
        self.context = context
        let client = SessionTransport(configuration: Self.withoutTraces(configuration()))
        handshake = client
        issue = nil
        phase = .working("Confirm that it is you.")
        defer { client.invalidateAndCancel() }
        do {
            try await authorize(context)
            try check(attempt)
            let authority = SignInAuthority(clock: clock)
            var mac = try record(context)
            host = PairingOffer.address(of: mac.origin)
            let key = try mac.unlock(context: context)
            if let token = mac.pendingToken {
                fingerprint = mac.fingerprint
                phase = .working("Approve this device on your Mac. Compare the characters first.")
                mac.identity = try await enroll(mac, token: token, through: client, attempt)
                mac.pendingToken = nil
                try store.save(mac)
                fingerprint = nil
            }
            guard let identity = mac.identity else { throw LinkError.wrongMac }
            phase = .working("Connecting to your Mac.")
            let first = try await post("challenge", ["key": mac.publicKey], to: mac.origin, through: client, attempt)
            guard let challenge = first.fields["challenge"], Self.isToken(challenge) else { throw LinkError.wrongMac }
            let text = ["ta-mobile-session-v1", challenge, mac.publicKey].joined(separator: "\n")
            let proof = try authority.signing { try key.signature(for: Data(text.utf8)) }.derRepresentation.base64EncodedString()
            let second = try await post("session", ["key": mac.publicKey, "challenge": challenge, "proof": proof],
                                        to: mac.origin, through: client, attempt)
            guard let handle = second.fields["session"], Self.isToken(handle),
                  second.fields["identity"] == identity else { throw LinkError.wrongMac }
            session = NativeSession(key: key, base: mac.origin.appending(path: "api"), challenge: handle,
                                    authority: authority, configuration: Self.withoutTraces(configuration()))
            handshake = nil
            phase = .ready
        } catch {
            // A lock or a newer attempt already shows its own state.
            guard self.attempt == attempt else { return }
            let cause = LinkError(opening: error)
            if cause == .codeRefused { try? store.forget() }
            lock()
            if cause == .revoked { phase = .revoked }
            issue = cause
        }
    }

    /// Asks until the owner has approved this device on the Mac. The gateway forgets a code after 5 minutes.
    private func enroll(_ mac: PairedMac, token: String, through client: SessionTransport, _ attempt: UUID) async throws -> String {
        let end = ContinuousClock.now + .seconds(180)
        while true {
            let reply = try await post("enroll", ["token": token, "key": mac.publicKey], to: mac.origin, through: client, attempt)
            if reply.status != 202 {
                guard let identity = reply.fields["identity"], !identity.isEmpty else { throw LinkError.wrongMac }
                return identity
            }
            guard ContinuousClock.now < end else { throw LinkError.approvalTimedOut }
            try await Task.sleep(for: pollPause)
            try check(attempt)
        }
    }

    private func post(_ path: String, _ fields: [String: String], to origin: URL, through client: SessionTransport,
                      _ attempt: UUID) async throws -> (status: Int, fields: [String: String]) {
        var request = URLRequest(url: origin.appending(path: "mobile/" + path), timeoutInterval: 12)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONEncoder().encode(fields)
        let (data, response) = try await client.data(for: request)
        try check(attempt)
        guard let http = response as? HTTPURLResponse else { throw LinkError.wrongMac }
        switch http.statusCode {
        case 200..<300: return (http.statusCode, (try? JSONDecoder().decode([String: String].self, from: data)) ?? [:])
        case 401, 403: throw path == "enroll" ? LinkError.codeRefused : .revoked
        default: throw LinkError.service(http.statusCode)
        }
    }

    private func check(_ attempt: UUID) throws {
        guard self.attempt == attempt else { throw CancellationError() }
    }

    private static func isToken(_ value: String) -> Bool { value.wholeMatch(of: /[0-9a-f]{64}/) != nil }

    /// No cookie, stored password or cached answer.
    private static func withoutTraces(_ configuration: URLSessionConfiguration) -> URLSessionConfiguration {
        configuration.httpShouldSetCookies = false
        configuration.urlCredentialStorage = nil
        configuration.urlCache = nil
        return configuration
    }

    // MARK: One turn

    /// Sends the text and returns the assistant's answer. Cancelling the calling task, or `cancelTurn`, also stops
    /// the assistant on the Mac. One turn at a time: the next one waits, also while the one before it is cancelled.
    /// `growing` gets the answer so far each time it grows.
    /// #14811: `marked` marks the turn as spoken, so the assistant takes no approval from it. A Mac that does not confirm the
    /// mark gets a cancel and no stream. Without it only `HeldTurn` stands between a spoken "yes" and an action, so it
    /// has no default value. The iPhone app does not mark its turns yet.
    func ask(_ text: String, marked: Bool, growing: AsyncThrowingStream<String, any Error>.Continuation? = nil) async throws -> String {
        guard !HeldTurn.matches(text) else { throw LinkError.approval }
        guard let session else { throw notConnected }
        let id = UUID()
        let task = Task {
            defer { asks.removeAll { $0.id == id } }
            do {
                while asks.first?.id != id { try await Task.sleep(for: .milliseconds(20)) }
                try Task.checkCancellation()
            } catch { throw LinkError.cancelledBeforeSending }
            // Never to another session than the one it was meant for.
            guard self.session === session else { throw notConnected }
            return try await turn(text, spoken: marked, session, growing)
        }
        asks.append(Ask(id: id, task: task))
        return try await withTaskCancellationHandler { try await task.value } onCancel: { task.cancel() }
    }

    /// Also the turns that wait: they are not sent.
    func cancelTurn() { for ask in asks { ask.task.cancel() } }

    /// Why: the assistant must not work on for an app that has left the screen, and the cancel needs a moment.
    /// What: cancels every turn and locks at once. Only the cancel may still use the old session, at most for
    /// `grace` and only while iOS lets the app run. A new session that the user starts meanwhile is not touched.
    /// Test: `leavingTheAppCancelsAndLocks`, `theEndOfTheBackgroundTimeEndsTheSession`, `aQuickReturnKeepsTheNewSession`
    @discardableResult
    func leaveScreen(holding time: any BackgroundTime = AppBackgroundTime(), grace: Duration = .seconds(3)) -> Task<Void, Never>? {
        cancelTurn()
        let ids = Set(asks.map(\.id))
        guard !ids.isEmpty, let old = session else {
            lock()
            return nil
        }
        // Out of the reach of `lock`: the cancel still has to be signed and sent.
        let oldContext = context
        session = nil
        context = nil
        lock()
        let finish: @MainActor () -> Void = {
            old.close()
            oldContext?.invalidate()
            time.end()
        }
        time.begin(expired: finish)
        return Task {
            let end = ContinuousClock.now + grace
            while asks.contains(where: { ids.contains($0.id) }), ContinuousClock.now < end {
                try? await Task.sleep(for: .milliseconds(20))
            }
            finish()
        }
    }

    /// Why: #14811: a conversation marks its turns only for an assistant that knows the mark.
    /// What: asks the Mac anew, for the assistant that gets the next turn. The session ends as in `speak`.
    /// Test: `aClearYesGivesTheGuardOfTheServer`, `aFailedCheckIsNamed` of Trusty Voice for the Mac
    func spokenMark() async throws -> SpokenMark {
        guard let session else { throw notConnected }
        do {
            let mark = try await AssistantClient(session: session, surface: surface).spokenMark(of: chat?.assistant)
            guard self.session === session else { throw CancellationError() }
            return mark
        } catch {
            guard self.session === session else { throw CancellationError() }
            guard (error as? AssistantClient.Refusal)?.status == 401 || error is SignInExpiry else { throw error }
            end(session)
            throw LinkError.expired
        }
    }

    // MARK: The voice

    /// Asks the Mac for the sound of an answer. It uses the session of the turns, so a lock ends it. A session that the
    /// Mac no longer accepts, or whose sign-in window ended, is over for the turns too: the app asks for the unlock and sends nothing more.
    /// A request that this app closed, by a lock or by leaving the screen, throws `CancellationError`: nothing has failed.
    /// Of `controls` only what the Mac named is sent. The Mac may need a while to name it, so `isAllowed`, the user's yes to
    /// Marin, is read after that wait. `conversation` is the id from the gateway (#14837); the iPhone app has none.
    func speak(_ answer: String, with controls: MarinControls = .today, conversation: String? = nil, receive: MarinClient.Receive,
               isAllowed: MarinClient.Allowed = { true }) async throws {
        guard let session else { throw notConnected }
        var sent = MarinControls.today
        if controls != .today {
            sent = try await limited(controls, session)
            guard await isAllowed() else { throw MarinProblem.turnedOff }
        }
        do { try await MarinClient(session: session).speak(answer, controls: sent, conversation: conversation, receive: receive) } catch {
            // The closed connection reports it as an error of the network.
            guard self.session === session else { throw CancellationError() }
            if MarinProblem(error) == .sessionEnded { end(session) }
            throw error
        }
    }

    func warmVoice() async {
        guard let session else { return }
        await MarinClient(session: session).warm()
    }

    /// Why: Trusty Voice for the Mac asks the gateway before a conversation with Marin (#14837), in the session of the turns.
    /// What: one request without a body under `api/speech`, sent once. Any status but 401 is returned. The session ends as in `speak`.
    /// Test: `MarinConversationsTests` of Trusty Voice for the Mac
    func speechRequest(_ method: String, _ parts: [String], timeout: TimeInterval) async throws -> (status: Int, data: Data) {
        guard let session else { throw notConnected }
        let url = parts.reduce(session.base.appending(path: "speech")) { $0.appending(path: $1) }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        request.httpMethod = method
        do {
            let (data, response) = try await session.transport.data(for: session.signed(request))
            guard let http = response as? HTTPURLResponse else { throw MarinProblem.broken }
            guard http.statusCode != 401 else { throw MarinProblem.sessionEnded }
            return (http.statusCode, data)
        } catch {
            guard self.session === session else { throw CancellationError() }
            if MarinProblem(error) == .sessionEnded { end(session) }
            throw error
        }
    }

    /// Why: an old voice service ignores the settings without a word, so nothing is sent before it has named them.
    /// What: asks once in a session. After no usable answer only a call with `again` asks once more, which the page "Your
    /// Mac" makes when it opens; a turn does not, because its answer would wait. Without a need for it nobody asks.
    /// Test: `theMacIsAskedOnceInASession`, `laterTurnsDoNotAskAMacThatDidNotAnswer`, `withNothingChangedNothingIsAsked`
    func askVoiceOffer(again: Bool = false) {
        let mayAsk = switch voiceOffer {
        case .unknown: true
        case .silent: again
        case .tooOld, .known: false
        }
        guard let session, offerRequest == nil, mayAsk else { return }
        offerRequest = Task {
            let answer = await MarinClient(session: session).offer()
            guard self.session === session else { return }
            offerRequest = nil
            voiceOffer = answer
        }
    }

    /// Waits for the Mac's answer; a cancel ends the wait at once.
    private func limited(_ controls: MarinControls, _ session: NativeSession) async throws -> MarinControls {
        if voiceOffer == .unknown { askVoiceOffer() }
        while voiceOffer == .unknown, offerRequest != nil { try await Task.sleep(for: .milliseconds(20)) }
        guard self.session === session else { throw CancellationError() }
        if case .known(let offer) = voiceOffer { return controls.limited(to: offer) }
        return .today
    }

    private var notConnected: LinkError { phase == .unpaired ? .unpaired : .locked }

    private func turn(_ text: String, spoken: Bool, _ session: NativeSession,
                      _ growing: AsyncThrowingStream<String, any Error>.Continuation?) async throws -> String {
        let client = AssistantClient(session: session, surface: surface)
        let chat = try await prepare(client)
        // In its own task: a cancel must not lose the id of the turn, which the cancel on the Mac needs.
        let id: String
        beforePost()
        do {
            id = try await Task {
                // A lock since `prepare`: nothing has left yet.
                guard self.session === session else { throw notConnected }
                return try await client.post(text, to: chat, spoken: spoken)
            }.value
        } catch let error as LinkError {
            throw error
        } catch let receipt as AssistantClient.Unmarked {
            throw LinkError.spokenUnmarked(cancelled: await stop(receipt.turn, in: chat, client) == .stopped)
        } catch let refusal as AssistantClient.Refusal where Self.isCertain(refusal.status) {
            if refusal.status == 404, self.chat == chat { self.chat = nil }
            throw notSent(refusal, session)
        } catch let expiry as SignInExpiry {
            // Refused before the signature, so nothing was sent.
            throw notSent(expiry, session)
        } catch { throw LinkError.notConfirmed }
        do {
            try Task.checkCancellation()
            return try await client.answer(to: id, in: chat, spoken: spoken, growing: growing)
        } catch {
            if Task.isCancelled { throw await stop(id, in: chat, client) }
            if let error = error as? LinkError { throw error }
            if (error as? AssistantClient.Refusal)?.status == 401 || error is SignInExpiry { end(session) }
            throw LinkError.noAnswer
        }
    }

    /// Everything before the post. Asking for the assistant first finds an unreachable Mac or an ended session
    /// while it is still certain that the turn was not sent.
    private func prepare(_ client: AssistantClient) async throws -> VoiceChat {
        do {
            let assistant = try await client.defaultAssistant()
            let chat = if let chat = self.chat { chat } else { try await client.newChat(with: assistant) }
            try Task.checkCancellation()
            guard session === client.session else { throw notConnected }
            self.chat = chat
            return chat
        } catch {
            if Task.isCancelled { throw LinkError.cancelledBeforeSending }
            throw notSent(error, client.session)
        }
    }

    /// Statuses that the gateway or the chat server gives before it takes a turn. 409 is not one of them: it means
    /// that the same signed request came before. Nor is a 5xx: the gateway may have lost the chat server's answer.
    private static func isCertain(_ status: Int) -> Bool { [400, 401, 403, 404, 413, 429].contains(status) }

    private func notSent(_ error: any Error, _ session: NativeSession) -> LinkError {
        guard self.session === session else { return notConnected }
        switch error {
        case let error as LinkError: return error
        case let refusal as AssistantClient.Refusal where refusal.status == 401:
            end(session)
            return .notSent("The session with your Mac has ended.")
        case let expiry as SignInExpiry:
            end(session)
            return .notSent(expiry.message)
        case let refusal as AssistantClient.Refusal: return .notSent("The Mac refused it (HTTP \(refusal.status)).")
        case is URLError: return .notSent("Your Mac cannot be reached. Check that it is awake and that both devices are online.")
        default: return .notSent("The Mac gave an answer that this app does not understand.")
        }
    }

    /// The gateway no longer accepts the session, or its sign-in window ended. A new unlock finds out whether the
    /// device was revoked.
    private func end(_ session: NativeSession) {
        guard self.session === session else { return }
        lock()
        issue = .expired
    }

    private func stop(_ id: String, in chat: VoiceChat, _ client: AssistantClient) async -> LinkError {
        // In its own task, because this one is already cancelled.
        switch try? await Task(operation: { try await client.stop(id, in: chat) }).value {
        case "interrupted", "failed": .stopped
        case "done": .stoppedTooLate
        default: .stopNotConfirmed
        }
    }
}
