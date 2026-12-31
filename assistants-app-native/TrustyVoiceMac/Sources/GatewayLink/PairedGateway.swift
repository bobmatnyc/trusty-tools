import ConversationTester
import Foundation
import LocalAuthentication
import Observation
import TrustyVoiceKit

/// Why: the conversation needs the assistant and Marin, and this app must hold no OpenAI key and no owner token.
/// What: `ConversationLink` over the iPhone app's `AssistantLink`: a paired device of the phone gateway, over https,
/// with a key in the Secure Enclave that needs Touch ID. Creating it reads the pairing only; it sends nothing and asks
/// for nothing. It writes no log.
/// Test: `GatewayPairingTests`, `GatewayTurnTests`, `MarinVoiceTests`; Touch ID, Keychain and gateway: by hand.
@MainActor @Observable public final class PairedGateway: ConversationLink {
    public let voice: any SpeechSource
    /// #14837: ask it before a conversation with Marin.
    public let marinConversations: MarinConversations
    private let link: AssistantLink
    /// Nobody reads the stream of a cancelled turn any more, so its uncertain end stays here.
    private var cancelProblem: LinkProblem?
    @ObservationIgnored private var turns: [UUID: Task<Void, Never>] = [:]

    public convenience init() {
        #if TEST_KEYS
        // A debug build has no Enclave key, so it never pairs and never touches the Keychain.
        let store = PairingStore(load: { nil }, save: { _ in throw LinkError.storage }, forget: {})
        self.init(link: AssistantLink(store: store, authorize: { _ in throw LinkError.noBiometrics }, surface: PairedGateway.surface))
        #else
        self.init(link: AssistantLink(authorize: PairedGateway.confirmOwner, surface: PairedGateway.surface))
        #endif
    }

    init(link: AssistantLink) {
        self.link = link
        voice = MarinVoice(link: link)
        marinConversations = MarinConversations(link: link)
    }

    static let surface = "macos"

    /// Before a key is made and before each session. There is no way with a password.
    private static func confirmOwner(_ context: LAContext) async throws {
        context.localizedFallbackTitle = ""
        guard context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: nil) else { throw LinkError.noBiometrics }
        guard try await context.evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics,
                                               localizedReason: "connect Trusty Voice to your assistant") else { throw LinkError.unlockCancelled }
    }

    // MARK: Pairing and session

    public var state: LinkState {
        switch link.phase {
        case .unpaired:
            if let offer = link.offer { return .offered(address: offer.address) }
            return .unpaired
        case .locked: return .locked
        case .working:
            if let characters = link.fingerprint { return .approving(characters: characters) }
            return .opening
        case .ready: return .ready
        case .revoked: return .revoked
        }
    }

    public var problem: LinkProblem? {
        if let issue = link.issue { return LinkProblem(issue) }
        return cancelProblem
    }

    public var address: String? { link.host }

    public var canUseTouchID: Bool { LAContext().canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: nil) }

    public func read(code: String) {
        guard link.phase == .unpaired else { return }
        cancelProblem = nil
        link.read(code: code)
    }

    public func dropOffer() { link.dropOffer() }

    public func pair(with address: String) async {
        guard let offer = link.offer, offer.address == address else { return }
        cancelProblem = nil
        await link.pair(with: offer)
    }

    public func unlock() async {
        cancelProblem = nil
        await link.unlock()
    }

    public func lock() {
        cancelProblem = nil
        link.lock()
    }

    public func leave() async { await link.leaveScreen()?.value }

    public func unpair() {
        cancelProblem = nil
        link.unpair()
    }

    // MARK: Turns

    public func requireSpokenTurns() async throws {
        let mark: SpokenMark
        do { mark = try await link.spokenMark() } catch {
            if Task.isCancelled || error is CancellationError { throw CancellationError() }
            throw SpokenTurnRefusal(error)
        }
        switch mark {
        case .known: return
        case .missing: throw SpokenTurnRefusal.needsUpdate
        case .absent: throw SpokenTurnRefusal.noAnswer
        case .unclear: throw SpokenTurnRefusal.unusableAnswer
        }
    }

    public var cancelsRunningTurn: Bool { true }

    /// `AssistantLink.ask` has the rules: one post at most, one turn at a time, a cancel also at the assistant.
    /// #14811: this is the only call of `ask` in this app, and it marks every turn as spoken.
    public func reply(to text: String) -> AsyncThrowingStream<String, any Error> {
        let (stream, output) = AsyncThrowingStream.makeStream(of: String.self, throwing: (any Error).self)
        cancelProblem = nil
        let id = UUID()
        let work = Task {
            defer { turns[id] = nil }
            do {
                _ = try await link.ask(text, spoken: true, growing: output)
                output.finish()
            } catch {
                let cause = error as? LinkError ?? .noAnswer
                let problem = LinkProblem(cause)
                if Task.isCancelled, cause.wasSent, cause != .stopped { cancelProblem = problem }
                output.finish(throwing: problem)
            }
        }
        turns[id] = work
        output.onTermination = { _ in work.cancel() }
        return stream
    }

    public func waitUntilIdle() async {
        // Each turn takes itself out before it ends. One that starts meanwhile is waited for too.
        while let work = turns.values.first { await work.value }
    }

    public func warmVoice() async { await link.warmVoice() }
}
