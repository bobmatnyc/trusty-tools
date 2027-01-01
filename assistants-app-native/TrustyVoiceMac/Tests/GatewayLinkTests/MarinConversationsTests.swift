import ConversationTester
import Foundation
import Testing
@testable import GatewayLink

private let startPath = "/api/speech/conversation"
private let usagePath = "/api/speech/usage"
private let id = "0123456789abcdef0123456789abcdef"
private let endPath = "/api/speech/conversation/\(id)/end"
/// Midnight in New York.
private let limitBody = #"{"error":"x","code":"marin_daily_limit","spent_today_usd":20.0136,"limit_usd":20,"resets_at":"2026-12-31T00:00:00-05:00"}"#
private let unavailableBody = #"{"error":"x","code":"marin_usage_unavailable"}"#
private let reset = Date(timeIntervalSince1970: 1_798_693_200)

private func usd(_ text: String) -> Decimal { Decimal(string: text, locale: Locale(identifier: "en_US_POSIX"))! }
private var limitReached: MarinRefusal { .dailyLimit(spent: usd("20.0136"), limit: 20, resets: reset) }

private let unreadableStarts: [(Int, String)] = [
    (200, ""), (200, "{}"), (200, #"{"id":"\#(id)"}"#), (200, #"{"id":"\#(id)","expires_after_idle_s":0}"#),
    (200, #"{"id":"\#(id)","expires_after_idle_s":"600"}"#), (200, #"{"id":"../x","expires_after_idle_s":600}"#),
    (204, ""), (404, "{}"), (429, "{}"), (503, "{}"), (429, unavailableBody), (503, limitBody),
    (429, #"{"code":"marin_daily_limit","limit_usd":20,"resets_at":"2026-12-31T00:00:00-05:00"}"#),
    (429, #"{"code":"marin_daily_limit","spent_today_usd":"20","limit_usd":20,"resets_at":"2026-12-31T00:00:00-05:00"}"#),
    (429, #"{"code":"marin_daily_limit","spent_today_usd":-1,"limit_usd":20,"resets_at":"2026-12-31T00:00:00-05:00"}"#),
    (429, #"{"code":"marin_daily_limit","spent_today_usd":20,"limit_usd":20}"#),
    (429, #"{"code":"marin_daily_limit","spent_today_usd":20,"limit_usd":20,"resets_at":"midnight"}"#)
]

private let failedEnds: [(FakeMac.Reply, MarinRefusal)] = [
    (FakeMac.Reply.fail(.networkConnectionLost), MarinRefusal.unreachable), (.fail(.timedOut), .unreachable),
    (.json(503, unavailableBody), .usageUnreadable), (.json(404, ""), .unusableAnswer), (.json(500, ""), .unusableAnswer)
]

private let sentLimits: [(String, Decimal?)] = [
    ("20", Decimal(20)), ("null", nil)
]

private let unreadableUsages: [(Int, String, MarinRefusal)] = [
    (503, "", MarinRefusal.usageUnreadable), (404, "", .unusableAnswer), (200, "{}", .unusableAnswer),
    (200, #"{"today":{"date":"2026-12-30","estimated_usd":1},"limit_reached":false}"#, .unusableAnswer),
    (200, #"{"today":{"date":"2026-12-30","estimated_usd":1},"limit_usd":20}"#, .unusableAnswer),
    (200, #"{"today":{"date":"2026-12-30"},"limit_usd":20,"limit_reached":false}"#, .unusableAnswer),
    (200, #"{"today":{"date":"2026-12-30","estimated_usd":-1},"limit_usd":20,"limit_reached":false}"#, .unusableAnswer)
]

/// The three requests against a gateway that is played in this process.
@MainActor @Suite(.timeLimit(.minutes(1)))
struct MarinConversationsTests {
    private let mac = FakeMac()
    private let gateway: PairedGateway
    private var marin: MarinConversations { gateway.marinConversations }

    init() {
        gateway = PairedGateway(link: AssistantLink(store: FakeKeychain().store, authorize: { _ in },
                                                    configuration: FakeMac.configuration, pollPause: .milliseconds(1),
                                                    surface: PairedGateway.surface))
    }

    private func pair() async throws {
        gateway.read(code: mac.code())
        await gateway.pair(with: mac.host)
        try #require(gateway.state == .ready)
    }

    private func until(_ ready: @MainActor () -> Bool) async throws {
        while !ready() {
            try Task.checkCancellation()
            try await Task.sleep(for: .milliseconds(1))
        }
    }

    private func refusal<Value>(_ work: @MainActor () async throws -> Value) async -> MarinRefusal? {
        do {
            _ = try await work()
            return nil
        } catch { return error as? MarinRefusal }
    }

    // MARK: Start

    @Test func aStartGivesTheIdAndTheIdleTime() async throws {
        try await pair()
        mac[startPath] = .json(200, #"{"id":"\#(id)","expires_after_idle_s":600}"#)
        #expect(try await marin.start() == MarinConversation(id: id, idleSeconds: 600))
        let request = try #require(mac.requests.last)
        #expect(request.method == "POST")
        #expect(request.path == startPath)
        #expect(request.body.isEmpty, "the gateway refuses a body here")
        #expect(request.headers["X-TA-Session"] == FakeMac.handle)
        #expect(request.headers["X-TA-Signature"] != nil)
    }

    @Test(arguments: [(429, limitBody, limitReached), (503, unavailableBody, MarinRefusal.usageUnreadable)])
    func aRefusedStartIsNamedAndNotRepeated(status: Int, body: String, expected: MarinRefusal) async throws {
        try await pair()
        mac[startPath] = .json(status, body)
        #expect(await refusal { try await marin.start() } == expected)
        #expect(mac.count(startPath) == 1)
        #expect(gateway.state == .ready, "turns and the written answer go on")
    }

    @Test(arguments: unreadableStarts)
    func anAnswerThatCannotBeReadStartsNothing(status: Int, body: String) async throws {
        try await pair()
        mac[startPath] = .json(status, body)
        #expect(await refusal { try await marin.start() } == .unusableAnswer)
    }

    @Test func withoutAPairingOrASessionNothingIsSent() async throws {
        #expect(await refusal { try await marin.start() } == .notPaired)
        #expect(await marin.end(id: id) == .notPaired)
        #expect(mac.requests.isEmpty)
        try await pair()
        gateway.lock()
        #expect(await refusal { try await marin.start() } == .notConnected)
        #expect(await refusal { try await marin.usage() } == .notConnected)
        #expect(await marin.end(id: id) == .notConnected)
        #expect(!mac.requests.contains { $0.path.hasPrefix("/api/") })
    }

    @Test(arguments: [URLError.Code.notConnectedToInternet, .networkConnectionLost, .timedOut])
    func withoutANetworkNothingStarts(code: URLError.Code) async throws {
        try await pair()
        mac[startPath] = .fail(code)
        mac[usagePath] = .fail(code)
        #expect(await refusal { try await marin.start() } == .unreachable)
        #expect(await refusal { try await marin.usage() } == .unreachable)
        #expect(mac.count(startPath) == 1)
        #expect(gateway.state == .ready)
    }

    @Test func aSessionThatIsOverLocks() async throws {
        try await pair()
        mac[startPath] = .json(401, "")
        #expect(await refusal { try await marin.start() } == .sessionEnded)
        #expect(gateway.state == .locked)
    }

    @Test func aCancelledStartIsNoRefusal() async throws {
        try await pair()
        mac[startPath] = .silence
        let starting = Task { try await marin.start() }
        try await until { mac.count(startPath) == 1 }
        starting.cancel()
        await #expect(throws: CancellationError.self) { try await starting.value }
        #expect(gateway.state == .ready)
    }

    // MARK: End

    @Test func anEndNamesTheConversation() async throws {
        try await pair()
        mac[endPath] = .json(204, "")
        #expect(await marin.end(id: id) == nil)
        let request = try #require(mac.requests.last)
        #expect(request.method == "POST")
        #expect(request.path == endPath)
        #expect(request.body.isEmpty)
    }

    @Test(arguments: failedEnds)
    func aFailedEndStopsNothing(reply: FakeMac.Reply, expected: MarinRefusal) async throws {
        try await pair()
        mac[endPath] = reply
        mac[startPath] = .json(200, #"{"id":"\#(id)","expires_after_idle_s":600}"#)
        #expect(await marin.end(id: id) == expected)
        #expect(mac.count(endPath) == 1, "the idle time of the gateway ends it")
        #expect(gateway.state == .ready)
        #expect(try await marin.start().id == id)
    }

    @Test func aCancelledTaskStillEndsItsConversation() async throws {
        try await pair()
        mac[endPath] = .json(204, "")
        let ending = Task {
            try? await Task.sleep(for: .seconds(30))
            return await marin.end(id: id)
        }
        ending.cancel()
        #expect(await ending.value == nil)
        #expect(mac.count(endPath) == 1)
    }

    @Test func aLockClosesTheEndThatIsUnderWay() async throws {
        try await pair()
        mac[endPath] = .silence
        let ending = Task { await marin.end(id: id) }
        try await until { mac.count(endPath) == 1 }
        gateway.lock()
        #expect(await ending.value == .notConnected)
    }

    @Test(arguments: ["", "../../assistants", String(id.dropLast()), id.uppercased()])
    func anIdOfAnotherFormIsNotSent(other: String) async throws {
        try await pair()
        let before = mac.requests.count
        #expect(await marin.end(id: other) == .unknownConversation)
        #expect(mac.requests.count == before)
    }

    // MARK: Usage

    @Test(arguments: sentLimits)
    func theUsageIsTheOneOfTheGateway(sent: String, limit: Decimal?) async throws {
        try await pair()
        mac[usagePath] = .json(200, #"""
        {"today":{"date":"2026-12-30","sessions":3,"seconds":1234.5,"usage":{},"estimated_usd":0.4938},
         "month":{"month":"2026-12","sessions":3,"seconds":1234.5,"usage":{},"estimated_usd":0.4938},
         "price_per_minute_usd":0.024,"spend_limit_usd":\#(sent),"limit_usd":\#(sent),"limit_reached":false}
        """#)
        #expect(try await marin.usage() == MarinUsage(day: "2026-12-30", spent: usd("0.4938"), limit: limit, limitReached: false))
        let request = try #require(mac.requests.last)
        #expect(request.method == "GET")
        #expect(request.path == usagePath)
        #expect(request.body.isEmpty)
    }

    @Test(arguments: unreadableUsages)
    func aUsageThatCannotBeReadIsAFailure(status: Int, body: String, expected: MarinRefusal) async throws {
        try await pair()
        mac[usagePath] = .json(status, body)
        #expect(await refusal { try await marin.usage() } == expected)
    }

    // MARK: Sentences

    @Test func eachRefusalHasOneSentence() {
        let all: [MarinRefusal] = [limitReached, .usageUnreadable, .unknownConversation, .notPaired, .notConnected, .sessionEnded,
                                   .unreachable, .unusableAnswer]
        let texts = all.map { $0.message(locale: Locale(identifier: "en_GB"), zone: .gmt) }
        #expect(Set(texts).count == all.count)
        for text in texts {
            #expect(text.hasSuffix("."))
            #expect(!text.contains(". "), "one sentence: \(text)")
        }
    }

    /// The gateway's midnight in New York is another hour, and in Tokyo another part of the day.
    /// The system decides about a leading zero. The space and the full stop keep "0:00" from passing for "10:00".
    @Test(arguments: [("America/New_York", "0:00"), ("Europe/Berlin", "6:00"), ("Asia/Tokyo", "14:00"), ("America/Los_Angeles", "21:00")])
    func theResetTimeIsInTheZoneOfTheUser(zone: String, time: String) throws {
        let text = limitReached.message(locale: Locale(identifier: "en_GB"), zone: try #require(TimeZone(identifier: zone)))
        #expect(text.hasSuffix(" \(time).") || text.hasSuffix(" 0\(time)."), "\(text)")
        #expect(text.contains(zone == "America/Los_Angeles" ? "30 Dec 2026" : "31 Dec 2026"), "\(text)")
        #expect(text.contains("20.01"))
        #expect(text.contains("20.00"))
    }

    @Test func theResetTimeHasTheFormatOfTheUser() {
        let text = limitReached.message(locale: Locale(identifier: "en_US"), zone: .gmt)
        #expect(text.contains("5:00"))
        #expect(text.contains("AM"))
        #expect(text.contains("$20.01"))
    }
}
