import Foundation
import Observation
import os

/// Why: only the assistant on the paired Mac answers. The app never repeats the user's words as an answer.
/// What: the assistant's answer or an error. Without a pairing `notice` says how to pair.
/// Test: `AssistantRepliesTests`, `PairingGuideTests`
final class AssistantReplies: ReplySource {
    private let link: AssistantLink
    private let state: ObservedState

    @MainActor init(link: AssistantLink) {
        self.link = link
        state = ObservedState(LinkState(link))
        follow()
    }

    var notice: String { Self.notice(state.value.phase) }
    var lost: LinkError? {
        switch state.value.phase {
        case .ready: nil
        case .unpaired: .unpaired
        case .locked, .working, .revoked: state.value.issue == .expired ? .expired : .locked
        }
    }

    /// Unlocks a paired Mac, so that no turn is spoken for nothing.
    func prepare() async throws {
        switch await link.phase {
        case .ready: break
        case .unpaired: throw LinkError.unpaired
        case .revoked: throw LinkError.revoked
        case .working: throw LinkError.connecting
        case .locked:
            // A stop in the meantime must not wait for the owner or the Mac.
            await withTaskCancellationHandler { await link.unlock() } onCancel: { [link] in Task { @MainActor in link.lock() } }
            guard await link.phase == .ready else { throw await link.issue ?? LinkError.connecting }
        }
        // `follow` may not have seen the unlock yet, and `lost` must not tell of the lock before it.
        await look()
    }

    /// Reads and stores in one step on the main actor: a lock between the two would be overwritten.
    @MainActor private func look() { state.value = LinkState(link) }

    func reply(to text: String) async throws -> Reply {
        guard await link.phase != .unpaired else { throw LinkError.unpaired }
        return Reply(text: try await link.ask(text, marked: false))
    }

    @MainActor private func follow() {
        state.value = withObservationTracking { LinkState(link) } onChange: { [weak self] in
            // The change is not made yet when this is called.
            Task { @MainActor in self?.follow() }
        }
    }

    private static func notice(_ phase: AssistantLink.Phase) -> String {
        switch phase {
        case .unpaired:
            "Conversation needs your assistant on your Mac, and no Mac is paired. On your Mac, open Paired Devices in Trusty Assistants and tap Pair device. Then tap “Pair with your Mac” below and scan the code. Until then the microphone stays off here. Dictation and meetings work without a Mac."
        case .ready: "Connected to your Mac. The text of each turn goes to your default assistant there. The sound of your voice stays on this device."
        case .locked, .working, .revoked: "A Mac is paired but not connected. Start asks you to unlock it first."
        }
    }
}

/// What `AssistantReplies` tells about the link.
private struct LinkState: Sendable {
    let phase: AssistantLink.Phase
    let issue: LinkError?
    @MainActor init(_ link: AssistantLink) { (phase, issue) = (link.phase, link.issue) }
}

/// The properties of a `ReplySource` are read without the main actor, so an `@Observable` class of the main actor cannot hold it.
private final class ObservedState: Observable, Sendable {
    private let registrar = ObservationRegistrar()
    private let state: OSAllocatedUnfairLock<LinkState>

    init(_ value: LinkState) { state = OSAllocatedUnfairLock(initialState: value) }

    var value: LinkState {
        get {
            registrar.access(self, keyPath: \.value)
            return state.withLock { $0 }
        }
        set { registrar.withMutation(of: self, keyPath: \.value) { state.withLock { $0 = newValue } } }
    }
}
