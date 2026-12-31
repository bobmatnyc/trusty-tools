import ConversationTester
import Foundation

/// Why: the gateway refuses a new conversation with Marin above the daily limit, so the app asks before it starts one.
/// What: the three requests of `marin_usage.py` in the gateway (#14837), in the session of the turns. Only an answer
/// that was read completely starts a conversation. It repeats no request, calculates no amount and writes no log.
/// Test: `MarinConversationsTests`
@MainActor public struct MarinConversations {
    let link: AssistantLink

    /// Throws a `MarinRefusal`, or `CancellationError` after a cancel or a lock. The gateway may have opened a
    /// conversation whose answer was lost. Nobody knows its id, and it ends there after 10 minutes without a request.
    public func start() async throws -> MarinConversation {
        struct Reply: Decodable { let id: String; let expires_after_idle_s: Int }
        let answer = try await ask("POST", ["conversation"])
        guard answer.status == 200 else { throw MarinRefusal(status: answer.status, body: answer.data) }
        guard let reply = try? JSONDecoder().decode(Reply.self, from: answer.data),
              Self.isID(reply.id), reply.expires_after_idle_s > 0 else { throw MarinRefusal.unusableAnswer }
        return MarinConversation(id: reply.id, idleSeconds: reply.expires_after_idle_s)
    }

    /// Nil when the gateway has confirmed the end. A failure needs no action and stops nothing: the conversation ends at
    /// the gateway after 10 minutes without a request. A cancel of the calling task does not cancel this request; a
    /// lock does, so end the conversation before `lock` or `leave`. It takes about 3 s when the gateway is silent.
    @discardableResult
    public func end(id: String) async -> MarinRefusal? {
        guard Self.isID(id) else { return .unknownConversation }
        return await Task { () -> MarinRefusal? in
            do {
                let answer = try await link.speechRequest("POST", ["conversation", id, "end"], timeout: 3)
                switch answer.status {
                case 204: return nil
                case 404: return .unknownConversation
                default: return MarinRefusal(status: answer.status, body: answer.data)
                }
            } catch { return MarinRefusal(error) }
        }.value
    }

    /// Throws as `start` does.
    public func usage() async throws -> MarinUsage {
        let answer = try await ask("GET", ["usage"])
        // This route sends its 503 without a code.
        if answer.status == 503 { throw MarinRefusal.usageUnreadable }
        guard answer.status == 200, let reply = try? JSONDecoder().decode(UsageReply.self, from: answer.data),
              !reply.today.date.isEmpty, reply.today.estimated_usd >= 0, (reply.limit_usd ?? 0) >= 0 else { throw MarinRefusal.unusableAnswer }
        return MarinUsage(day: reply.today.date, spent: reply.today.estimated_usd, limit: reply.limit_usd, limitReached: reply.limit_reached)
    }

    private func ask(_ method: String, _ parts: [String]) async throws -> (status: Int, data: Data) {
        do { return try await link.speechRequest(method, parts, timeout: 12) } catch {
            if Task.isCancelled || error is CancellationError { throw CancellationError() }
            throw MarinRefusal(error)
        }
    }

    /// The form that the gateway gives and takes (`CONVERSATION` in `marin_usage.py`). It also keeps other text out of the path.
    private static func isID(_ value: String) -> Bool { value.wholeMatch(of: /[0-9a-f]{32}/) != nil }
}

private struct UsageReply: Decodable {
    struct Day: Decodable { let date: String; let estimated_usd: Decimal }
    let today: Day
    let limit_usd: Decimal?
    let limit_reached: Bool

    enum CodingKeys: CodingKey { case today, limit_usd, limit_reached }

    init(from decoder: any Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        // `null` means that no limit is set. A missing field must not look like it.
        guard fields.contains(.limit_usd) else { throw MarinProblem.broken }
        today = try fields.decode(Day.self, forKey: .today)
        limit_usd = try fields.decodeIfPresent(Decimal.self, forKey: .limit_usd)
        limit_reached = try fields.decode(Bool.self, forKey: .limit_reached)
    }
}

extension MarinRefusal {
    /// An answer that is not a success. The speech request gets the same two refusals.
    init(status: Int, body: Data) {
        struct Code: Decodable { let code: String }
        struct Limit: Decodable { let spent_today_usd: Decimal; let limit_usd: Decimal; let resets_at: Date }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .iso8601
        self = .unusableAnswer
        switch (status, (try? decoder.decode(Code.self, from: body))?.code) {
        case (429, "marin_daily_limit"):
            guard let limit = try? decoder.decode(Limit.self, from: body), limit.spent_today_usd >= 0, limit.limit_usd >= 0 else { return }
            self = .dailyLimit(spent: limit.spent_today_usd, limit: limit.limit_usd, resets: limit.resets_at)
        case (503, "marin_usage_unavailable"): self = .usageUnreadable
        default: break
        }
    }

    /// No answer came, or the session is over.
    init(_ error: any Error) {
        self = switch MarinProblem(error) {
        case .notConnected: (error as? LinkError) == .unpaired ? .notPaired : .notConnected
        case .sessionEnded: .sessionEnded
        case .unreachable: .unreachable
        // A lock closed the request.
        default: error is CancellationError ? .notConnected : .unusableAnswer
        }
    }
}
