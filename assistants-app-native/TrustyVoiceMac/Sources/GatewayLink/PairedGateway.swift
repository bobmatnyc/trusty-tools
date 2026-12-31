import ConversationTester
import Foundation
import LocalAuthentication
import Observation
import TrustyVoiceKit

/// What holds back a spoken "yes" or a decline (#14811). In both cases the app does not send one.
enum ApprovalGuard: Sendable {
    /// Each turn is marked as spoken, and a turn without the echo of the mark is cancelled.
    case server
    /// The turns go out as those of the iPhone app, without a mark.
    case appOnly
}

/// Why: #14811: a conversation with the guard of the server must not lose it in the middle, whatever the Mac says later.
/// What: the turns of one conversation. The guard is a constant, so only a new conversation can have another one.
/// Test: `aConversationKeepsItsGuard`
@MainActor final class GatewayConversation: AssistantTurn {
    let approvalGuard: ApprovalGuard
    private let gateway: PairedGateway

    init(_ gateway: PairedGateway, guardedBy approvalGuard: ApprovalGuard) {
        self.gateway = gateway
        self.approvalGuard = approvalGuard
    }

    let cancelsRunningTurn = true
    func reply(to text: String) -> AsyncThrowingStream<String, any Error> { gateway.reply(to: text, guardedBy: approvalGuard) }
    func waitUntilIdle() async { await gateway.waitUntilIdle() }
    func takeUnsent() -> String? { gateway.takeUnsent() }
}

/// Why: the conversation needs the assistant and Marin, and this app must hold no OpenAI key and no owner token.
/// What: `ConversationLink` over the iPhone app's `AssistantLink`: a paired device of the phone gateway, over https,
/// with a key in the Secure Enclave that needs Touch ID. Creating it reads the pairing only; it sends nothing and asks
/// for nothing. It writes no log.
/// Test: `GatewayPairingTests`, `GatewayTurnTests`, `MarinVoiceTests`; Touch ID, Keychain and gateway: by hand.
@MainActor @Observable public final class PairedGateway: ConversationLink {
    /// #14837: ask it before a conversation with Marin.
    public let marinConversations: MarinConversations
    private let link: AssistantLink
    /// Nobody reads the stream of a cancelled turn any more, so its uncertain end stays here.
    private var cancelProblem: LinkProblem?
    @ObservationIgnored private var turns: [UUID: Task<Void, Never>] = [:]
    /// The words of the last turn, if it was cancelled before the post or refused.
    @ObservationIgnored private var unsent: String?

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
        marinConversations = MarinConversations(link: link)
    }

    static let surface = "macos"

    public var marin: any MarinService { marinConversations }
    public func voice(in ticket: MarinTicket) -> any SpeechSource { MarinVoice(link: link, ticket: ticket) }
    public let heldWords = HeldWords(problem: LinkProblem(LinkError.approval)) { HeldTurn.matches($0) }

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

    public func openConversation() async throws -> any AssistantTurn {
        let mark: SpokenMark
        do { mark = try await link.spokenMark() } catch {
            if Task.isCancelled || error is CancellationError { throw CancellationError() }
            throw SpokenTurnRefusal(error)
        }
        switch mark {
        case .known: return GatewayConversation(self, guardedBy: .server)
        case .unknown: return GatewayConversation(self, guardedBy: .appOnly)
        case .unclear: throw SpokenTurnRefusal.unusableAnswer
        }
    }

    /// `AssistantLink.ask` has the rules: one post at most, one turn at a time, a cancel also at the assistant, no short "yes" and no decline.
    /// #14811: this is the only call of `ask` in this app.
    func reply(to text: String, guardedBy approvalGuard: ApprovalGuard) -> AsyncThrowingStream<String, any Error> {
        let (stream, output) = AsyncThrowingStream.makeStream(of: String.self, throwing: (any Error).self)
        cancelProblem = nil
        unsent = nil
        let id = UUID()
        let work = Task {
            defer { turns[id] = nil }
            do {
                _ = try await link.ask(text, marked: approvalGuard == .server, growing: output)
                output.finish()
            } catch {
                let cause = error as? LinkError ?? .noAnswer
                let problem = LinkProblem(cause)
                if Task.isCancelled, cause.wasSent, cause != .stopped { cancelProblem = problem }
                // Also without a cancel: the refusal can come just before it. A "yes" or a decline is never joined to other words.
                if !cause.wasSent, cause != .approval { unsent = text }
                output.finish(throwing: problem)
            }
        }
        turns[id] = work
        output.onTermination = { _ in work.cancel() }
        return stream
    }

    func waitUntilIdle() async {
        // Each turn takes itself out before it ends. One that starts meanwhile is waited for too.
        while let work = turns.values.first { await work.value }
    }

    func takeUnsent() -> String? {
        defer { unsent = nil }
        return unsent
    }

    public func warmVoice() async { await link.warmVoice() }
}
