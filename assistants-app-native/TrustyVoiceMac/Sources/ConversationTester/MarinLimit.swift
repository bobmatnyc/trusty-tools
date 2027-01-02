import Foundation
import os

// #14837: what the gateway says about the daily limit for Marin. Every amount and time here is one that it sent.

/// Why: only a conversation that the gateway knows may go on above the daily limit.
/// What: the name of a running conversation. It ends after `idleSeconds` without a request for speech. Never log the id.
/// Test: `aStartGivesTheIdAndTheIdleTime`
public struct MarinConversation: Equatable, Sendable {
    public let id: String
    public let idleSeconds: Int

    public init(id: String, idleSeconds: Int) {
        self.id = id
        self.idleSeconds = idleSeconds
    }
}

/// Why: the model is tried without a gateway.
/// What: the three requests of the gateway about a conversation with Marin; `MarinConversations` in GatewayLink has the rules.
@MainActor public protocol MarinService: Sendable {
    /// Throws a `MarinRefusal`, or `CancellationError`.
    func start() async throws -> MarinConversation
    @discardableResult func end(id: String) async -> MarinRefusal?
    func usage() async throws -> MarinUsage
}

/// Why: the voice of a running conversation is one object, but the gateway ends an id after a time without speech.
/// What: the id for the next request for speech, and when the last one began.
/// Test: `aLongSilenceStartsAnotherMarinConversation`
public final class MarinTicket: Sendable {
    private struct State { var conversation: MarinConversation; var used: ContinuousClock.Instant }
    private let state: OSAllocatedUnfairLock<State>

    public init(_ conversation: MarinConversation, at now: ContinuousClock.Instant = .now) {
        state = OSAllocatedUnfairLock(initialState: State(conversation: conversation, used: now))
    }

    public var id: String { state.withLock { $0.conversation.id } }

    /// The id for a request that goes out now.
    public func use(at now: ContinuousClock.Instant = .now) -> String {
        state.withLock { state in
            state.used = now
            return state.conversation.id
        }
    }

    /// The gateway may have ended the conversation, or could before the answer to a new turn is spoken. It ends an unused one after
    /// `idleSeconds`, and then checks each request against the daily limit, so a new one is started a minute before.
    public func isIdle(at now: ContinuousClock.Instant = .now) -> Bool {
        state.withLock { now - $0.used >= .seconds($0.conversation.idleSeconds - 60) }
    }

    public func renew(_ conversation: MarinConversation, at now: ContinuousClock.Instant = .now) {
        state.withLock { $0 = State(conversation: conversation, used: now) }
    }
}

/// Why: the user sees what Marin costs before the limit stops a new conversation.
/// What: the spending of the gateway's day, in USD. The gateway names the day, not the time when it ends.
/// Test: `theUsageIsTheOneOfTheGateway`
public struct MarinUsage: Equatable, Sendable {
    /// The gateway's own day, as 2026-12-31.
    public let day: String
    public let spent: Decimal
    /// Nil when the gateway has no limit.
    public let limit: Decimal?
    public let limitReached: Bool

    public init(day: String, spent: Decimal, limit: Decimal?, limitReached: Bool) {
        self.day = day
        self.spent = spent
        self.limit = limit
        self.limitReached = limitReached
    }
}

/// Why: the user must know why Marin does not start, and no unclear answer may count as a permission.
/// What: why the gateway did not do what was asked, with one sentence for each case. No case holds an id or a token.
/// Test: `eachRefusalHasOneSentence`, `theResetTimeIsInTheZoneOfTheUser`
public enum MarinRefusal: LocalizedError, Equatable, Sendable {
    /// USD, and the time from which the gateway starts conversations again.
    case dailyLimit(spent: Decimal, limit: Decimal, resets: Date)
    case usageUnreadable
    case unknownConversation
    case notPaired
    /// Paired, without a session.
    case notConnected
    case sessionEnded
    case unreachable
    case unusableAnswer

    public var errorDescription: String? { message() }

    public func message(locale: Locale = .autoupdatingCurrent, zone: TimeZone = .autoupdatingCurrent) -> String {
        switch self {
        case .dailyLimit(let spent, let limit, let resets):
            let money = Decimal.FormatStyle.Currency(code: "USD", locale: locale)
            let time = Date.FormatStyle(date: .abbreviated, time: .shortened, locale: locale, calendar: locale.calendar, timeZone: zone)
            return "Marin has used \(spent.formatted(money)) of today's \(limit.formatted(money)), so a new conversation can start only from \(resets.formatted(time))."
        case .usageUnreadable: return "The gateway of Trusty Assistants cannot check what Marin has cost today, so try again in a moment."
        case .unknownConversation: return "This conversation with Marin has already ended, so start a new one."
        case .notPaired: return "Trusty Voice is not paired with Trusty Assistants, so pair it before you start a conversation."
        case .notConnected: return "Trusty Voice is not connected to your assistant, so unlock it first."
        case .sessionEnded: return "The session with your assistant has ended, so unlock to start a new one."
        case .unreachable: return "The gateway of Trusty Assistants cannot be reached, so check the network and Tailscale."
        case .unusableAnswer: return "The gateway of Trusty Assistants gave an answer that Trusty Voice does not understand, so it may need an update."
        }
    }
}
