import SwiftUI
import LocalAuthentication
import CryptoKit

final class NativeSession: Sendable {
    let base: URL
    let transport: SessionTransport
    let signer: P256.Signing.PrivateKey
    let challenge: String
    /// The sign-in window that every request signature checks (#13125).
    let authority: SignInAuthority
    private let process: Process
    private let input: FileHandle

    init(port: Int, signer: P256.Signing.PrivateKey, challenge: String, process: Process, input: FileHandle,
         configuration: URLSessionConfiguration = .ephemeral, authority: SignInAuthority = SignInAuthority()) {
        self.authority = authority
        self.base = URL(string: "http://127.0.0.1:\(port)/api")!
        self.signer = signer
        self.challenge = challenge
        self.process = process
        self.input = input
        configuration.httpShouldSetCookies = false
        configuration.urlCredentialStorage = nil
        configuration.connectionProxyDictionary = [:]
        self.transport = SessionTransport(configuration: configuration)
    }

    func close() {
        authority.end()
        transport.invalidateAndCancel()
        try? input.close()
        if process.isRunning { process.terminate() }
    }

    static func open(context: LAContext, authority: SignInAuthority) throws -> NativeSession {
        guard let resources = Bundle.main.resourceURL else { throw ChatError("Missing app resources.") }
        let folder = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                                appropriateFor: nil, create: false)
        let blob = folder.appendingPathComponent("Trusty Native Session/mac-unlock.sealed")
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
    private let record: SignInRecord
    /// Makes the cache of an enrollment. No default: a test that forgets its own would use the login Keychain (#14631).
    private let cache: @MainActor (String) -> ConversationCache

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
         cache: @escaping @MainActor (String) -> ConversationCache) {
        self.clock = clock
        self.cache = cache
        modelMemory = model.map { ModelMemory($0) }
        self.record = record ?? SignInRecord(clock: clock)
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
        store = ChatStore(api: ChatAPI(session: session), cache: owner.map { cache($0) }, draftBox: draftBox)
    }

    /// Every few seconds, also behind a lock: gives the memory of an unused speech model back.
    /// Test: `testTheGateReleasesTheModelOnlyWhenNoConversationDictates`.
    func checkModel() { modelMemory?.check(busy: dictations.busy, active: NSApplication.shared.isActive) }
    func appIsActive() { modelMemory?.prepare() }

    /// A timer calls it from the start on, so an idle window also locks; every signature checks on its own.
    /// While locked, it deletes saved conversations whose sign-in is too old.
    /// Test: `testMacDeletesSavedConversationsWhileLocked`.
    func checkExpiry() {
        guard let authority = session?.authority else { return record.discardIfStale() }
        if let reason = authority.check() { expire(reason, from: authority) }
    }

    private func expire(_ reason: SignInExpiry, from authority: SignInAuthority) {
        guard session?.authority === authority else { return }
        if reason.endsSaved { record.discard() }
        lock()
        error = reason.message
    }

    func unlock() async {
        guard !busy, store == nil else { return }
        let auth = LAContext()
        context = auth
        busy = true
        error = nil
        defer {
            auth.invalidate()
            if context === auth { context = nil; busy = false }
        }
        var failure: NSError?
        guard auth.canEvaluatePolicy(.deviceOwnerAuthentication, error: &failure) else {
            error = failure?.localizedDescription ?? "macOS could not authenticate this account."
            return
        }
        do {
            guard try await auth.evaluatePolicy(.deviceOwnerAuthentication,
                       localizedReason: "Unlock Trusty Assistants and sign this session’s requests.") else {
                throw ChatError("Authentication did not unlock this session.")
            }
            guard context === auth else { return }
            // #13125: the twelve-hour cap counts from this sign-in.
            record.signedIn()
            let session = try NativeSession.open(context: auth, authority: SignInAuthority(clock: clock))
            guard context === auth else { session.close(); return }
            let enrollment = Bundle.main.url(forResource: "enrollment", withExtension: "json")
                .flatMap { try? Data(contentsOf: $0) }
                .flatMap { try? JSONDecoder().decode([String: String].self, from: $0) }
            start(session, owner: enrollment?["publicKey"])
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
    }
}

struct SessionView: View {
    @State private var gate = SessionGate(cache: { ConversationCache(identity: $0) })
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
                    if let error = gate.error { Text(error).foregroundStyle(Foundry.secondary).multilineTextAlignment(.center) }
                    Button("Unlock with Touch ID or Password") { Task { await gate.unlock() } }
                        .buttonStyle(.borderedProminent).disabled(gate.busy)
                }.padding(40).frame(maxWidth: .infinity, maxHeight: .infinity)
                    .foregroundStyle(Foundry.text)
            }
        }
        .frame(minWidth: 770, minHeight: 570)
        .background(Foundry.canvas).tint(Foundry.accent)
        .safeAreaInset(edge: .top, spacing: 0) {
            if update.availableID != nil {
                HStack(spacing: 12) {
                    Image(systemName: "arrow.triangle.2.circlepath").foregroundStyle(Foundry.accent)
                    VStack(alignment: .leading) {
                        Text("A new build is ready.").font(.headline)
                        if let detail = update.error ?? relaunchBlocker {
                            Text(detail).font(.caption).foregroundStyle(Foundry.secondary)
                        }
                    }
                    Spacer()
                    Button("Later") { update.later() }
                    Button("Relaunch") { if relaunchBlocker == nil { update.relaunch() } }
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
