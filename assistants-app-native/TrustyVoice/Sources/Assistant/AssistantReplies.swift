import Foundation
import Observation
import os

/// Why: without a pairing the app must work as before and say so; with one it must never repeat words as an answer.
/// What: the local test only while no Mac is paired, otherwise the assistant or an error.
/// Test: `AssistantRepliesTests`
final class AssistantReplies: ReplySource {
    private let link: AssistantLink
    private let local = LocalReplySource()
    private let text: ObservedText
    /// The conversation counts on the Mac, so a turn must not get a local reply when the pairing is removed.
    private let expectsMac = OSAllocatedUnfairLock(initialState: false)

    @MainActor init(link: AssistantLink) {
        self.link = link
        text = ObservedText(Self.notice(link.phase))
        follow()
    }

    var notice: String { text.value }

    /// Unlocks a paired Mac, so that no turn is spoken for nothing.
    func prepare() async throws {
        let phase = await link.phase
        expectsMac.withLock { $0 = phase != .unpaired }
        switch phase {
        case .unpaired, .ready: return
        case .revoked: throw LinkError.revoked
        case .working: throw LinkError.connecting
        case .locked:
            // A stop in the meantime must not wait for the owner or the Mac.
            await withTaskCancellationHandler { await link.unlock() } onCancel: { [link] in Task { @MainActor in link.lock() } }
            guard await link.phase == .ready else { throw await link.issue ?? LinkError.connecting }
        }
    }

    func reply(to text: String) async throws -> Reply {
        let isPaired = await link.phase != .unpaired
        let expected = expectsMac.withLock { expects in
            defer { expects = isPaired }
            return expects
        }
        if isPaired { return Reply(text: try await link.ask(text)) }
        // Said once; after that the local test goes on as without a pairing.
        guard !expected else { throw LinkError.unpaired }
        return try await local.reply(to: text)
    }

    @MainActor private func follow() {
        text.value = withObservationTracking { Self.notice(link.phase) } onChange: { [weak self] in
            // The change is not made yet when this is called.
            Task { @MainActor in self?.follow() }
        }
    }

    private static func notice(_ phase: AssistantLink.Phase) -> String {
        switch phase {
        case .unpaired: LocalReplySource().notice
        case .ready: "Connected to your Mac. The text of each turn goes to your default assistant there. Sound stays on this device."
        case .locked, .working, .revoked: "A Mac is paired but not connected. Start asks you to unlock it first."
        }
    }
}

/// `ReplySource.notice` is read without the main actor, so an `@Observable` class of the main actor cannot hold it.
private final class ObservedText: Observable, Sendable {
    private let registrar = ObservationRegistrar()
    private let state: OSAllocatedUnfairLock<String>

    init(_ value: String) { state = OSAllocatedUnfairLock(initialState: value) }

    var value: String {
        get {
            registrar.access(self, keyPath: \.value)
            return state.withLock { $0 }
        }
        set { registrar.withMutation(of: self, keyPath: \.value) { state.withLock { $0 = newValue } } }
    }
}
