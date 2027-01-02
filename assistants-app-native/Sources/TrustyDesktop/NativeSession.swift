import SwiftUI
import LocalAuthentication
import CryptoKit

/// The key that signs a session's requests: a key made for one local Dev session, or this Mac's Secure Enclave
/// key that is paired with Prod (#14728).
enum MacSigningKey: Sendable {
    case session(P256.Signing.PrivateKey)
    case enclave(SecureEnclave.P256.Signing.PrivateKey)

    func signature(for data: Data) throws -> P256.Signing.ECDSASignature {
        switch self {
        case .session(let key): return try key.signature(for: data)
        case .enclave(let key): return try key.signature(for: data)
        }
    }
}

final class NativeSession: Sendable {
    let base: URL
    let transport: SessionTransport
    let signer: MacSigningKey
    let challenge: String
    /// True for Prod: each request names the gateway handle in `X-TA-Session` (#14728).
    let mobileSession: Bool
    /// The sign-in window that every request signature checks (#13125).
    let authority: SignInAuthority
    /// Dev only: the local verifier process and its input.
    private let process: Process?
    private let input: FileHandle?

    init(port: Int, signer: P256.Signing.PrivateKey, challenge: String, process: Process, input: FileHandle,
         configuration: URLSessionConfiguration = .ephemeral, authority: SignInAuthority = SignInAuthority()) {
        self.authority = authority
        self.base = URL(string: "http://127.0.0.1:\(port)/api")!
        self.signer = .session(signer)
        self.challenge = challenge
        self.mobileSession = false
        self.process = process
        self.input = input
        configuration.httpShouldSetCookies = false
        configuration.urlCredentialStorage = nil
        configuration.connectionProxyDictionary = [:]
        self.transport = SessionTransport(configuration: configuration)
    }

    /// A Prod session: `base` is the production gateway's /api, and `handle` the gateway session it opened (#14728).
    init(remote base: URL, signer: MacSigningKey, handle: String, configuration: URLSessionConfiguration = .ephemeral,
         authority: SignInAuthority) {
        self.authority = authority
        self.base = base
        self.signer = signer
        self.challenge = handle
        self.mobileSession = true
        self.process = nil
        self.input = nil
        configuration.httpShouldSetCookies = false
        configuration.urlCredentialStorage = nil
        configuration.connectionProxyDictionary = [:]
        self.transport = SessionTransport(configuration: configuration)
    }

    func close() {
        authority.end()
        transport.invalidateAndCancel()
        try? input?.close()
        if let process, process.isRunning { process.terminate() }
    }

    /// Dev only: starts the local verifier and opens a session with the sealed Mac unlock key.
    static func open(context: LAContext, authority: SignInAuthority, unlockKey: URL?) throws -> NativeSession {
        guard let resources = Bundle.main.resourceURL else { throw ChatError("Missing app resources.") }
        guard let blob = unlockKey else { throw ChatError("Dev has no unlock key on this Mac.") }
        let identity = try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: Data(contentsOf: blob),
                                                                authenticationContext: context)
        let process = Process()
        let toGateway = Pipe(), fromGateway = Pipe()
        process.standardInput = toGateway
        process.standardOutput = fromGateway
        process.executableURL = URL(fileURLWithPath: "/opt/homebrew/bin/python3")
        process.arguments = ["-I", resources.appendingPathComponent("gateway.py").path, "--mac-unlock"]
        try process.run()
        func line() throws -> String {
            var data = Data()
            while data.count < 128, let byte = try fromGateway.fileHandleForReading.read(upToCount: 1), !byte.isEmpty {
                if byte.first == 10 { return String(decoding: data, as: UTF8.self) }
                data.append(byte)
            }
            throw ChatError("The signed-session verifier could not start. Check the enrollment and Python runtime.")
        }
        do {
            let challenge = try line()
            let signer = P256.Signing.PrivateKey()
            let pub = signer.publicKey.x963Representation.base64EncodedString()
            let grant = ["ta-session-v1", challenge, String(getuid()), pub].joined(separator: "\n")
            let proof = try identity.signature(for: Data(grant.utf8)).derRepresentation.base64EncodedString()
            var data = try JSONEncoder().encode(["key": pub, "proof": proof])
            data.append(10)
            try toGateway.fileHandleForWriting.write(contentsOf: data)
            guard let port = Int(try line()), (1...65535).contains(port) else { throw ChatError("Invalid session port.") }
            return NativeSession(port: port, signer: signer, challenge: challenge,
                                 process: process, input: toGateway.fileHandleForWriting, authority: authority)
        } catch {
            try? toGateway.fileHandleForWriting.close()
            if process.isRunning { process.terminate() }
            throw error
        }
    }
}

@MainActor @Observable
final class SessionGate {
    var store: ChatStore?
    var busy = false
    var error: String?
    /// Progress of a Prod pairing or sign-in (#14728).
    private(set) var status: String?
    /// The pairing link pasted for Prod; read only while no Prod pairing is saved.
    var prodLink = ""
    /// The service this window talks to, kept across restarts (#14728).
    private(set) var target: ServiceTarget
    /// Where `target` keeps its caches, drafts and Keychain items.
    private(set) var storage: ServiceStorage
    private(set) var prodPaired = false
    private var context: LAContext?
    private(set) var session: NativeSession?
    /// #13703: unsent words and files outlive a lock. Memory only.
    private(set) var draftBox = DraftBox()
    /// #14631: with the drafts, so that Send after a lock still waits for words that a model is making.
    private(set) var dictations = ThreadDictations()
    /// #14631: nil in a build without a model.
    let modelMemory: ModelMemory?
    /// The enrolled public key that `draftBox` and the conversation cache belong to.
    private var draftOwner: String?
    private let clock: SignInClock
    /// A test's record; nil uses the record of `storage`.
    private let givenRecord: SignInRecord?
    private var record: SignInRecord { givenRecord ?? storage.record(clock: clock) }
    private let defaults: UserDefaults
    private let connect: ServiceConnect
    /// Makes the cache of an enrollment in the storage of `target`. No default: a test that forgets its own would use
    /// the login Keychain (#14631).
    private let cache: @MainActor (ServiceStorage, String) -> ConversationCache

    /// What a relaunch would lose, also behind a lock (#13703).
    var unsentWork: String? {
        if dictations.busy { return "Finish your dictation before relaunching." } // #14631
        if draftBox.importing || draftBox.drafts.values.contains(where: { !$0.isEmpty })
            || draftBox.attachments.values.contains(where: { !$0.isEmpty }) {
            return "Send or clear your drafts before relaunching."
        }
        return nil
    }

    init(clock: SignInClock = .live, record: SignInRecord? = nil, model: (any SpeechModel)? = SpeechModels.builtIn,
         defaults: UserDefaults = .standard, connect: ServiceConnect = .live,
         cache: @escaping @MainActor (ServiceStorage, String) -> ConversationCache) {
        self.clock = clock
        self.cache = cache
        modelMemory = model.map { ModelMemory($0) }
        givenRecord = record
        self.defaults = defaults
        self.connect = connect
        // #14728: a build without a Prod host opens Dev and says why; the stored choice stays.
        let stored = ServiceTarget.stored(in: defaults)
        let target: ServiceTarget = stored == .prod && connect.prodOrigin == nil ? .dev : stored
        self.target = target
        storage = connect.storage(target)
        refreshPairing()
        if target != stored { error = ServiceTarget.prodNotConfigured }
    }

    /// Why the service can't be switched now; nil when it can.
    var switchBlocker: String? {
        if busy { return "Finish unlocking before switching service." }
        if let store, store.creating || !store.busy.isEmpty { return "Wait for active requests to finish before switching service." }
        if unsentWork != nil { return "Send or clear your drafts before switching service." }
        return nil
    }

    /// Why: Dev and Prod share no session, drafts or cache, and the choice must outlive a restart (#14728).
    /// What: locks the session, drops the drafts held in memory, takes the storage of `next` and stores the choice.
    /// Refused while unlocking, while a request runs, with unsent words, or for Prod in a build without a Prod host.
    /// Test: `testSwitchingLocksAndTheChoiceOutlivesARestart`, `testSwitchingWithUnsentWordsIsRefused`,
    /// `testWithoutAProdHostProdIsRefusedAndDevStays`.
    func choose(_ next: ServiceTarget) {
        guard next != target else { return }
        if next == .prod, connect.prodOrigin == nil { error = ServiceTarget.prodNotConfigured; return }
        if let switchBlocker { error = switchBlocker; return }
        lock()
        draftBox = DraftBox()
        dictations = ThreadDictations()
        draftOwner = nil
        target = next
        storage = connect.storage(next)
        prodLink = ""
        next.store(in: defaults)
        refreshPairing()
    }

    /// Deletes this Mac's Prod pairing; the next Prod sign-in needs a new pairing link.
    func forgetProdPairing() {
        guard target == .prod, store == nil, !busy else { return }
        do { try prodSignIn?.store.forget() } catch { self.error = error.localizedDescription }
        refreshPairing()
    }

    /// The Prod sign-in of `storage`; nil in a build without a Prod host.
    private var prodSignIn: ProdSignIn? { connect.prodOrigin.map { connect.prod(storage, $0) } }

    private func refreshPairing() { prodPaired = target == .prod && prodSignIn?.isPaired == true }

    private func prodInvitation() throws -> PairingInvitation? {
        let text = prodLink.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }
        guard let link = URL(string: text) else { throw ChatError("Paste the whole pairing link.") }
        return try PairingInvitation(link)
    }

    /// Why: a lock drops the store, but the same enrollment must find its unsent words again (#13703).
    /// What: starts a store on the held drafts. Another enrollment, or an unknown one, gets an empty box.
    /// The gate locks when the session's sign-in window ends (#13125).
    /// Test: `testLockKeepsUnsentWordsAndFilesForTheSameEnrollmentOnly`, `testMacSessionGateLocksAtCap`.
    func start(_ session: NativeSession, owner: String?) {
        if owner == nil || draftOwner != owner {
            draftBox = DraftBox()
            dictations = ThreadDictations()
            draftOwner = owner
        }
        self.session = session
        let authority = session.authority
        authority.onExpiry { [weak self] reason in
            Task { @MainActor [weak self] in self?.expire(reason, from: authority) }
        }
        store = ChatStore(api: ChatAPI(session: session), cache: owner.map { cache(storage, $0) }, draftBox: draftBox)
    }

    /// Every few seconds, also behind a lock: gives the memory of an unused speech model back.
    /// Test: `testTheGateReleasesTheModelOnlyWhenNoConversationDictates`.
    func checkModel() { modelMemory?.check(busy: dictations.busy, active: NSApplication.shared.isActive) }
    func appIsActive() { modelMemory?.prepare() }

    /// A timer calls it from the start on, so an idle window also locks; every signature checks on its own.
    /// While locked, it deletes saved conversations whose sign-in is too old. The service not chosen has no
    /// session, so its saved conversations and their keys go by its own record, locked or not (#14728).
    /// Test: `testMacDeletesSavedConversationsWhileLocked`, `testTheCapAlsoDeletesTheOtherServicesConversations`.
    func checkExpiry() {
        for other in ServiceTarget.allCases where other != target {
            connect.storage(other).record(clock: clock).discardIfStale()
        }
        guard let authority = session?.authority else { return record.discardIfStale() }
        if let reason = authority.check() { expire(reason, from: authority) }
    }

    private func expire(_ reason: SignInExpiry, from authority: SignInAuthority) {
        guard session?.authority === authority else { return }
        if reason.endsSaved { record.discard() }
        lock()
        error = reason.message
    }

    /// Why: Dev and Prod sign in differently, and a Prod failure must never become a Dev session (#14728).
    /// What: Dev opens the local verifier, as before. Prod signs in to the production gateway with this Mac's
    /// paired key, or pairs first with the pasted link; with neither, it asks for the link before Touch ID.
    /// A Prod failure is shown in `error` and nothing else is tried.
    /// Test: `testA502ShowsTheErrorAndNeverReachesDev`, `testATLSFailureShowsTheErrorAndNeverReachesDev`,
    /// `testAnUnpairedProdAsksForTheLinkBeforeTouchID`.
    func unlock() async {
        guard !busy, store == nil else { return }
        let target = self.target, storage = self.storage
        var invite: PairingInvitation?
        var signIn: ProdSignIn?
        if target == .prod {
            guard let prod = prodSignIn else { error = ServiceTarget.prodNotConfigured; return }
            signIn = prod
            do { invite = try prodInvitation() } catch { self.error = error.localizedDescription; return }
            guard invite != nil || prod.isPaired else {
                error = "Paste the pairing link from the production host to pair this Mac."
                return
            }
        }
        let auth = LAContext()
        context = auth
        busy = true
        error = nil
        defer {
            auth.invalidate()
            if context === auth { context = nil; busy = false; status = nil }
            refreshPairing()
        }
        do {
            try await connect.authorize(auth, target)
            guard context === auth else { return }
            // #13125: the twelve-hour cap counts from this sign-in.
            record.signedIn()
            let authority = SignInAuthority(clock: clock)
            switch target {
            case .dev:
                let (session, owner) = try connect.openDev(auth, authority, storage)
                guard context === auth else { session.close(); return }
                start(session, owner: owner)
            case .prod:
                guard let signIn else { throw ChatError(ServiceTarget.prodNotConfigured) }
                let opened = try await signIn.open(context: auth, authority: authority, invite: invite) { [weak self] in
                    self?.status = $0
                }
                guard context === auth, self.target == .prod else { opened.session.close(); return }
                prodLink = ""
                // #14728: no handle renewal yet; a 401 from Prod locks, and the next unlock opens a new handle.
                let session = opened.session
                session.transport.recover(with: .init(
                    handle: { [weak session] in session?.challenge },
                    resign: { [weak session] request in
                        guard let session else { throw SignInExpiry.locked }
                        return try session.signed(request)
                    },
                    renew: { _ in false },
                    refuse: { [weak self] in Task { @MainActor [weak self] in self?.expire(.refused, from: authority) } }))
                start(session, owner: opened.owner)
            }
        } catch {
            if context === auth { self.error = error.localizedDescription }
        }
    }

    func lock() {
        context?.invalidate()
        context = nil
        session?.close()
        session = nil
        store?.close()
        store = nil
        busy = false
        error = nil
        status = nil
    }
}

struct SessionView: View {
    @State private var gate = SessionGate(cache: { $0.cache(identity: $1) })
    @State private var update = BuildUpdate()
    @State private var editingCanvas = false

    private var relaunchBlocker: String? {
        if editingCanvas { return "Close the canvas editor before relaunching." }
        if gate.busy { return "Finish unlocking before relaunching." }
        if let store = gate.store, store.creating || !store.busy.isEmpty {
            return "Wait for active requests to finish before relaunching."
        }
        return gate.unsentWork
    }

    /// Prod only: the pairing link of the production host, or the way to forget the saved pairing (#14728).
    @ViewBuilder private var prodPairing: some View {
        if gate.prodPaired {
            Button("Forget Prod Pairing") { gate.forgetProdPairing() }.disabled(gate.busy)
        } else {
            TextField("Pairing link from the production host", text: $gate.prodLink)
                .textFieldStyle(.roundedBorder).frame(maxWidth: 420).disabled(gate.busy)
        }
    }

    var body: some View {
        Group {
            if let store = gate.store {
                WorkspaceShell(store: store, lock: { gate.lock() }, editingCanvas: { editingCanvas = $0 }) { openSettings, _ in
                    DesktopView(store: store, openSettings: openSettings, dictations: gate.dictations)
                }
            } else {
                VStack(spacing: 16) {
                    Image(systemName: "touchid").font(.system(size: 50)).foregroundStyle(Foundry.accent)
                    Text("Unlock Trusty Assistants").font(.title)
                    Text("\(gate.target.title): \(gate.target.detail)").foregroundStyle(Foundry.secondary)
                    if gate.target == .prod { prodPairing }
                    if let status = gate.status { Text(status).foregroundStyle(Foundry.secondary) }
                    if let error = gate.error { Text(error).foregroundStyle(Foundry.secondary).multilineTextAlignment(.center) }
                    Button(gate.target == .prod ? "Unlock Prod with Touch ID" : "Unlock with Touch ID or Password") {
                        Task { await gate.unlock() }
                    }
                    .buttonStyle(.borderedProminent).disabled(gate.busy)
                }.padding(40).frame(maxWidth: .infinity, maxHeight: .infinity)
                    .foregroundStyle(Foundry.text)
            }
        }
        .frame(minWidth: 770, minHeight: 570)
        .background(Foundry.canvas).tint(Foundry.accent)
        // #14728: the service is always in the title and the toolbar, locked or not.
        .navigationTitle("Trusty Native · \(gate.target.title)")
        .toolbar { ToolbarItem(placement: .status) { ServicePicker(gate: gate) } }
        .safeAreaInset(edge: .top, spacing: 0) {
            if update.availableID != nil || update.staged != nil {
                HStack(spacing: 12) {
                    Image(systemName: "arrow.triangle.2.circlepath").foregroundStyle(Foundry.accent)
                    VStack(alignment: .leading) {
                        Text(update.staged.map { "Build \($0.number) is ready." } ?? "A new build is ready.").font(.headline)
                        if let detail = update.error ?? relaunchBlocker {
                            Text(detail).font(.caption).foregroundStyle(Foundry.secondary)
                        }
                    }
                    Spacer()
                    Button("Later") { update.later() }
                    // #14911: a staged build installs through install-ta-mac-app.sh after the quit.
                    Button(update.availableID == nil ? "Relaunch to update" : "Relaunch") {
                        if relaunchBlocker == nil { update.relaunch() }
                    }
                        .disabled(relaunchBlocker != nil || update.relaunching)
                }
                .padding(12).background(Foundry.raised).foregroundStyle(Foundry.text)
            }
        }
        .task {
            while !Task.isCancelled {
                update.check()
                gate.checkExpiry()
                gate.checkModel()
                do { try await Task.sleep(for: .seconds(3)) } catch { return }
            }
        }
        .task { await gate.unlock() }
        .onDisappear { gate.lock() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in gate.appIsActive() }
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.willSleepNotification)) { _ in gate.lock() }
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.sessionDidResignActiveNotification)) { _ in gate.lock() }
        .onReceive(DistributedNotificationCenter.default().publisher(for: Notification.Name("com.apple.screenIsLocked"))) { _ in gate.lock() }
    }
}
