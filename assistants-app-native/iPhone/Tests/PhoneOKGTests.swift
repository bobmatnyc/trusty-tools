import os
import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// Answers the six reads of the knowledge as the phone's gateway does. All names and texts are invented.
final class OKGMac: URLProtocol, @unchecked Sendable {
    struct Request: Sendable { let path: String; let fields: [String: String]; let raw: String; let headers: [String: String]
        var read: String { String(path.split(separator: "/").last ?? "") } }
    typealias Answer = @Sendable (Request) -> (status: Int, body: String)
    private struct State: Sendable { var requests: [Request] = []; var answer: Answer?; var exact = false }
    private static let state = OSAllocatedUnfairLock(initialState: State())
    static var requests: [Request] { state.withLock { $0.requests } }
    /// `exact`: also a `show` without an id gets the answer of the test.
    static func reset(exact: Bool = false, _ answer: Answer? = nil) { state.withLock { $0 = State(answer: answer, exact: exact) } }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        guard let url = request.url else { return }
        var body = Data()
        if let stream = request.httpBodyStream {
            stream.open()
            var buffer = [UInt8](repeating: 0, count: 1024)
            while case let count = stream.read(&buffer, maxLength: buffer.count), count > 0 { body.append(contentsOf: buffer.prefix(count)) }
            stream.close()
        }
        let fields = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any]
        let seen = Request(path: url.path, fields: fields?.compactMapValues { $0 as? String } ?? [:], raw: String(decoding: body, as: UTF8.self), headers: request.allHTTPHeaderFields ?? [:])
        let answer = Self.state.withLock { $0.requests.append(seen); return $0.answer } ?? Self.garden
        var (status, text) = answer(seen)
        // As the gateway: a `show` without an id is refused when the switch is on.
        if status == 200, seen.read == "show", seen.raw == "{}", !Self.state.withLock({ $0.exact }) { (status, text) = Self.refusal(400, "invalid_input") }
        guard status > 0, let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: nil) else {
            client?.urlProtocol(self, didFailWithError: URLError(.cannotConnectToHost))
            return
        }
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    static func refusal(_ status: Int, _ kind: String?) -> (status: Int, body: String) {
        (status, kind.map { #"{"error":"fixed","kind":"\#($0)"}"# } ?? "<html>refused</html>")
    }

    // MARK: Invented knowledge

    static func entry(_ id: String, _ title: String, _ type: String, sources: String = "[]", total: Int = 0) -> String {
        #"{"id":"\#(id)","title":"\#(title)","type":"\#(type)","sources":\#(sources),"sources_total":\#(total)}"#
    }
    static let source = #"[{"source_id":"notes","kind":"docstore","timestamp":"2026-01-02T03:04:05Z","trust":"internal","later":1},{"timestamp":"last spring"}]"#
    static let river = entry("people/river-stone", "River Stone", "person", sources: source, total: 3)
    static let shade = entry("organisations/shade-garden", "The Shade Garden", "organisation")
    static let fern = entry("plants/fern", "Fern", "plant")

    static func page(_ request: Request, _ items: [String], total: Int? = nil, next: String? = nil, skipped: Int = 0) -> (status: Int, body: String) {
        let name = request.path.split(separator: "/").dropLast(2).last ?? ""
        return (200, #"""
        {"version":1,"command":"\#(request.read)","instance":"\#(name)","skipped":{"total":\#(skipped),"reasons":{}},"total":\#(total ?? items.count),
        "limit":50,"next_cursor":\#(next.map { "\"\($0)\"" } ?? "null"),"items":[\#(items.joined(separator: ","))]}
        """#)
    }

    static func link(_ label: String, _ entry: String?, direction: String = "out", state: String = "resolved", to: String = "x",
                     candidates: [String] = [], total: Int = 0) -> String {
        #"{"label":"\#(label)","direction":"\#(direction)","state":"\#(state)","link":"\#(to)","entry":\#(entry ?? "null"),"candidates":[\#(candidates.joined(separator: ","))],"candidates_total":\#(total)}"#
    }

    static func shown(_ request: Request, _ entry: String, text: String, from: Int = 0, end: Int = 10, next: String? = nil,
                      links: [String] = [], linksTotal: Int? = nil, linksNext: String? = nil) -> (status: Int, body: String) {
        let quoted = (try? JSONEncoder().encode(text)).map { String(decoding: $0, as: UTF8.self) } ?? "\"\""
        let name = request.path.split(separator: "/").dropLast(2).last ?? ""
        func cursor(_ value: String?) -> String { value.map { "\"\($0)\"" } ?? "null" }
        return (200, #"""
        {"version":1,"command":"show","instance":"\#(name)","skipped":{"total":0,"reasons":{}},"entry":\#(entry),
        "properties":[{"name":"aliases","value":["Riv",1,null],"cut":false},{"name":"works_at","value":"[[The Shade Garden]]","cut":false},
        {"name":"since","value":2019,"cut":false},{"name":"address","value":{"town":"Lisbon","street":"Oak Lane"},"cut":false},
        {"name":"summary","value":"A long account of the garden, its beds and its paths","cut":true}],"properties_total":7,
        "body":{"text":\#(quoted),"from":\#(from),"end":\#(end),"total":900,"cut":\#(next != nil)},
        "links":{"total":\#(linksTotal ?? links.count),"limit":50,"next_cursor":\#(cursor(linksNext)),"items":[\#(links.joined(separator: ","))]},
        "next_cursor":\#(cursor(next))}
        """#)
    }

    static let garden: Answer = { request in
        switch request.read {
        case "types": page(request, [#"{"type":"organisation","count":14}"#, #"{"type":"person","count":27}"#, #"{"type":"plant","count":63}"#,
                                     #"{"type":"untyped","count":2}"#], skipped: 3)
        case "list": page(request, [river, entry("people/ash-field", "Ash Field", "person"), entry("people/wren-hollow", "Wren Hollow", "person")], total: 27, next: "3.0123456789abcdef")
        case "suggest": page(request, [river, entry("places/river-path", "River Path", "place")])
        case "search": page(request, [river.dropLast() + #","passage":{"field":"body","before":"plants the ","hit":"river","after":" bank with ferns every spring"}}"#,
                                      fern.dropLast() + #","passage":null}"#])
        case "neighbours": page(request, [link("grows", fern)], total: 5)
        default: shown(request, request.fields["id"] == "plants/fern" ? fern : river,
                       text: "# Notes\n\nPlants the bank of the river with [[Fern|ferns]].\n\n- Water in the morning\n- Shade until noon\n\n| Bed | Plants |\n| --- | --- |\n| North | 12 |\n| South | 9 |",
                       next: "65536.0123456789abcdef",
                       links: [link("works_at", shade), link("grows", fern, direction: "in"),
                               link("knows", nil, state: "ambiguous", to: "Ash", candidates: [entry("people/ash-field", "Ash Field", "person"), entry("plants/ash", "Ash", "plant")], total: 12),
                               link("lives_in", nil, state: "unresolved", to: "Oak Lane")], linksTotal: 5, linksNext: "4.0123456789abcdef")
        }
    }
}

@MainActor @Observable private final class ExplorerSession { var open = true }

private struct ExplorerSessionView<Content: View>: View {
    let session: ExplorerSession
    @ViewBuilder let content: () -> Content
    var body: some View { if session.open { content() } else { Text("Locked") } }
}

/// Holds each read until the test answers it, also when it was ended meanwhile.
@MainActor private final class HeldReads {
    var waiting: [CheckedContinuation<OKGPage<OKGTypeCount>, any Error>] = []
    func read(_ cursor: String?) async throws -> OKGPage<OKGTypeCount> { try await withCheckedThrowingContinuation { waiting.append($0) } }
    static func page(_ type: String) -> OKGPage<OKGTypeCount> {
        OKGPage(version: 1, command: "types", instance: "sample", skipped: .init(total: 0), total: 1, next_cursor: nil, items: [.init(type: type, count: 1)])
    }
}

/// Why: the Explorer shows text from the owner's messages, so a wrong or late answer must not appear and nothing may stay (#14391).
/// What: the real reads against a stub gateway, the way through the entries, and the real page.
/// Test: this file.
@MainActor final class PhoneOKGTests: XCTestCase {
    private var window: UIWindow?

    override func setUp() async throws { OKGMac.reset() }
    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
    }

    static func api() -> ChatAPI {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [OKGMac.self]
        return ChatAPI(session: NativeSession(key: .simulator(.init()), base: URL(string: "https://fixture.invalid/api")!,
                                              challenge: "fixture", configuration: config))
    }

    private func browser(_ assistant: String = "sample") -> OKGBrowser { OKGBrowser(api: Self.api(), assistant: assistant, session: nil) }

    private func wait(_ what: String, until done: () -> Bool) async throws {
        for _ in 0..<100 where !done() { try await Task.sleep(for: .milliseconds(50)) }
        XCTAssertTrue(done(), what)
    }

    private func entry(_ step: OKGStep?) throws -> OKGEntryState {
        guard case .entry(let state) = try XCTUnwrap(step) else { throw ChatError("This step is no entry.") }
        return state
    }

    private func sample(_ id: String, _ title: String) throws -> OKGEntry {
        try JSONDecoder().decode(OKGEntry.self, from: Data(OKGMac.entry(id, title, "person").utf8))
    }

    // MARK: Requests and answers

    func testEachReadSendsOnlyItsFields() async throws {
        let browser = browser()
        browser.start()
        try await wait("types") { browser.types.items.count == 4 }
        browser.open(type: "person")
        try await wait("list") { OKGMac.requests.count == 2 }
        browser.open(type: nil)
        try await wait("all") { OKGMac.requests.count == 3 }
        browser.query = " river "
        try await wait("suggest") { OKGMac.requests.count == 4 }
        browser.search()
        try await wait("search") { OKGMac.requests.count == 5 }
        browser.open(try sample("people/river-stone", "River Stone"))
        try await wait("show") { OKGMac.requests.count == 6 }
        XCTAssertEqual(OKGMac.requests.map(\.path), ["types", "list", "list", "suggest", "search", "show"].map { "/api/console/assistants/sample/okg/" + $0 })
        XCTAssertEqual(OKGMac.requests.map(\.fields), [[:], ["type": "person"], [:], ["query": "river"], ["query": "river"], ["id": "people/river-stone"]])
        XCTAssertEqual(OKGMac.requests.first?.raw, #"{"limit":200}"#)
        for request in OKGMac.requests {
            XCTAssertFalse(request.raw.contains("null"), request.raw)
            XCTAssertNil(request.headers["Origin"])
            XCTAssertNotNil(request.headers["X-TA-Signature"])
        }
    }

    private static let refusals: [(status: Int, kind: String?, problem: OKGProblem)] = [
        (403, "okg_off", .off), (401, "session", .session), (404, "not_found", .noEntry), (409, "ambiguous", .ambiguous), (409, "changed", .changed),
        (409, "superseded", .superseded), (429, "busy", .busy), (500, "unreadable", .damaged), (503, "outdated", .outdated),
        (503, "unavailable", .unavailable), (400, "invalid_input", .unexpected), (401, nil, .session), (404, nil, .outdated),
        (403, nil, .unavailable), (409, nil, .unavailable), (400, nil, .unavailable), (413, nil, .unavailable), (0, nil, .unreachable)]

    /// Through the real reads: a list and an entry show the problem, never an empty answer, and "Try again" reads anew.
    func testNoRefusalLooksLikeAnEmptyAnswer() async throws {
        for (status, kind, problem) in Self.refusals {
            let name = "\(status) \(kind ?? "-")"
            OKGMac.reset { _ in OKGMac.refusal(status, kind) }
            let browser = browser()
            browser.start()
            browser.open(try sample("people/river-stone", "River Stone"))
            let state = try entry(browser.steps.last)
            try await wait(name) { browser.types.problem != nil && state.problem != nil }
            XCTAssertEqual(browser.types.state, .problem(problem), name)
            XCTAssertEqual(state.problem, problem, name)
            XCTAssertNil(state.shown, name)
            OKGMac.reset()
            browser.types.again()
            state.again()
            try await wait(name + ", again") { browser.types.state == .complete && state.shown != nil && state.problem == nil }
            browser.clear()
        }
    }

    func testARefusedSearchShowsItsProblem() async throws {
        for (status, kind, problem) in [(400, "invalid_input", OKGProblem.noQuery), (403, "okg_off", .off)] {
            OKGMac.reset { _ in OKGMac.refusal(status, kind) }
            let browser = browser()
            browser.query = "river"
            try await wait("titles") { browser.suggestions.state == .problem(problem) }
            browser.search()
            try await wait("results") { browser.results.state == .problem(problem) }
            browser.clear()
        }
    }

    /// The switch can be turned off, and the Mac can go away, after a page was shown.
    func testARefusalAfterAnAnswerShowsItsProblem() async throws {
        OKGMac.reset { request in
            request.fields["cursor"] != nil ? OKGMac.refusal(403, "okg_off")
                : request.read == "show" ? OKGMac.shown(request, OKGMac.river, text: "one ", end: 4, next: "4.a", links: [OKGMac.link("grows", OKGMac.fern)], linksTotal: 2, linksNext: "1.b")
                : OKGMac.page(request, [OKGMac.river], total: 2, next: "1.a")
        }
        let browser = browser()
        browser.open(type: nil)
        guard case .type(let type) = browser.steps[0] else { return XCTFail("no list") }
        browser.open(try sample("people/river-stone", "River Stone"))
        let state = try entry(browser.steps.last)
        try await wait("answers") { type.list.state == .more && state.shown != nil }
        type.list.more()
        state.moreText()
        state.links.more()
        try await wait("problems") { type.list.problem != nil && state.problem != nil && state.links.problem != nil }
        XCTAssertEqual(type.list.state, .problem(.off))
        XCTAssertEqual(state.links.state, .problem(.off))
        XCTAssertEqual(state.problem, .off)
        OKGMac.reset { _ in OKGMac.refusal(500, "unreadable") }
        browser.query = "river"
        try await wait("titles") { browser.suggestions.state == .problem(.damaged) }
        XCTAssertTrue(browser.suggestions.items.isEmpty)
    }

    /// Only the last page can say that there is nothing.
    func testAnEmptyPageBeforeTheLastIsNotTheEnd() async throws {
        OKGMac.reset { request in OKGMac.page(request, [], total: 3, next: request.fields["cursor"] == nil ? "3.a" : nil) }
        let browser = browser()
        browser.open(type: nil)
        guard case .type(let type) = browser.steps[0] else { return XCTFail("no list") }
        XCTAssertEqual(type.list.state, .loading)
        try await wait("more") { type.list.state == .more }
        type.list.more()
        try await wait("empty") { type.list.state == .empty }
    }

    func testAnAnswerThatIsNotTheContractIsAProblem() async throws {
        for body in ["", "<html></html>", "{}", #"{"version":1,"command":"types","instance":"sample"}"#] {
            OKGMac.reset { _ in (200, body) }
            let browser = browser()
            browser.start()
            try await wait(body) { browser.types.state == .problem(.unexpected) }
        }
    }

    /// #14438: the Explorer offers what this returns.
    func testOnlyAssistantsTheMacAllowsAreOffered() async throws {
        let names = ["sample", "second", "has.dot", "third"], api = Self.api()
        let gateway: @Sendable (Set<String>) -> OKGMac.Answer = { on in
            { request in on.contains { request.path.contains("/\($0)/") } ? OKGMac.refusal(400, "invalid_input") : OKGMac.refusal(403, "okg_off") }
        }
        for (on, offered) in [(["third", "sample"], ["sample", "third"]), ([], [])] as [(Set<String>, [String])] {
            OKGMac.reset(gateway(on))
            let found = try await api.allowedOKG(names)
            XCTAssertEqual(found, offered)
            XCTAssertEqual(OKGMac.requests.map(\.path), ["sample", "second", "third"].map { "/api/console/assistants/\($0)/okg/show" })
            XCTAssertEqual(Set(OKGMac.requests.map(\.raw)), ["{}"], "a request that reads nothing")
        }
    }

    /// #14438: only the two answers of the gateway to an empty `show` count.
    func testAnyOtherAnswerTellsNothingAboutTheSwitch() async throws {
        let shown = OKGMac.shown(.init(path: "/api/console/assistants/sample/okg/show", fields: [:], raw: "{}", headers: [:]), OKGMac.river, text: "x")
        let answers: [(answer: (status: Int, body: String), problem: OKGProblem)] = [
            ((200, "<html>portal</html>"), .unexpected), (shown, .unexpected), ((200, #"{"kind":"invalid_input"}"#), .unexpected),
            ((200, #"{"kind":"okg_off"}"#), .unexpected), ((500, #"{"kind":"okg_off"}"#), .unexpected), (OKGMac.refusal(400, nil), .unavailable),
            (OKGMac.refusal(403, nil), .unavailable), (OKGMac.refusal(503, "unavailable"), .unavailable), (OKGMac.refusal(401, nil), .session),
            (OKGMac.refusal(404, nil), .outdated), ((0, ""), .unreachable)]
        for (answer, problem) in answers {
            OKGMac.reset(exact: true) { _ in answer }
            do {
                let found = try await Self.api().allowedOKG(["sample"])
                XCTFail("\(answer) gave \(found)")
            } catch { XCTAssertEqual(error as? OKGProblem, problem, "\(answer)") }
        }
    }

    /// #14438: what the page says about the check; `has.dot` has no reads of its own that would say it.
    func testAFailedCheckIsShownWithoutAKnowledgeRouteToo() async throws {
        let allowed = OKGAllowed(), names = ["sample", "has.dot"]
        XCTAssertEqual(allowed.notice("has.dot", of: names), .checking)
        XCTAssertNil(allowed.notice("sample", of: names))
        OKGMac.reset { _ in OKGMac.refusal(503, "unavailable") }
        await allowed.check(Self.api(), names)
        XCTAssertEqual(names.map { allowed.notice($0, of: names) }, [.problem(.unavailable), .problem(.unavailable)])
        XCTAssertEqual(allowed.names, [])
        OKGMac.reset { _ in OKGMac.refusal(403, "okg_off") }
        await allowed.check(Self.api(), names)
        XCTAssertEqual(names.map { allowed.notice($0, of: names) }, [nil, .problem(.off)], "the reads of sample say it themselves")
        XCTAssertEqual(allowed.notice("has.dot", of: ["has.dot"]), .chooseAnother, "no switch would help")
        OKGMac.reset()
        await allowed.check(Self.api(), names)
        XCTAssertEqual(names.map { allowed.notice($0, of: names) }, [nil, .chooseAnother])
        XCTAssertEqual(allowed.names, ["sample"])
    }

    func testEveryProblemHasItsOwnText() {
        XCTAssertEqual(OKGProblem.off.title(device: "iPad"), "Turn on OKG for this iPad at your Mac")
        let all: [OKGProblem] = [.off, .session, .noEntry, .ambiguous, .changed, .superseded, .busy, .damaged, .outdated, .noQuery, .unavailable, .unreachable, .unexpected]
        XCTAssertEqual(Set(all.map { $0.title(device: "iPad") }).count, all.count)
        XCTAssertTrue(all.allSatisfy { !$0.detail.isEmpty })
        XCTAssertTrue(OKGProblem.off.detail.contains("Read knowledge (OKG)"), "the name of the switch on the Mac")
    }

    func testAnAnswerForAnotherAssistantIsThrownAway() async throws {
        for (good, wrong) in [("\"instance\":\"sample\"", "\"instance\":\"second\""), ("\"command\":\"types\"", "\"command\":\"list\""), ("\"version\":1", "\"version\":2")] {
            OKGMac.reset { request in
                let answer = OKGMac.garden(request)
                return (answer.status, answer.body.replacingOccurrences(of: good, with: wrong))
            }
            let browser = browser()
            browser.start()
            try await wait(wrong) { browser.types.problem != nil }
            XCTAssertEqual(browser.types.problem, .unexpected, wrong)
            XCTAssertTrue(browser.types.items.isEmpty, wrong)
        }
    }

    func testAnOlderAnswerIsThrownAway() async throws {
        let list = OKGList<OKGTypeCount>(), held = HeldReads()
        list.ask(held.read)
        try await wait("first") { held.waiting.count == 1 }
        list.ask(held.read)
        try await wait("second") { held.waiting.count == 2 }
        held.waiting[1].resume(returning: HeldReads.page("new"))
        try await wait("newest") { list.items.map(\.type) == ["new"] }
        held.waiting[0].resume(returning: HeldReads.page("old"))
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(list.items.map(\.type), ["new"])
        list.ask(held.read)
        try await wait("third") { held.waiting.count == 3 }
        list.clear()
        held.waiting[2].resume(returning: HeldReads.page("late"))
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertTrue(list.items.isEmpty, "nothing comes after the end")
        XCTAssertFalse(list.asked)
    }

    /// These reads go on after they were ended, as an answer does that had already arrived.
    func testAnOlderAnswerOfAnEntryIsThrownAway() async throws {
        var held: [CheckedContinuation<OKGShown, any Error>] = []
        func shown(_ text: String) throws -> OKGShown {
            let request = OKGMac.Request(path: "/api/console/assistants/sample/okg/show", fields: [:], raw: "", headers: [:])
            return try JSONDecoder().decode(OKGShown.self, from: Data(OKGMac.shown(request, OKGMac.river, text: text, next: "10.a", links: [OKGMac.link("grows", OKGMac.fern)]).body.utf8))
        }
        let state = OKGEntryState(try sample("people/river-stone", "River Stone")) { _ in
            try await withCheckedThrowingContinuation { held.append($0) }
        } relations: { _ in throw OKGProblem.unavailable }
        state.load()
        try await wait("first") { held.count == 1 }
        state.load()
        try await wait("second") { held.count == 2 }
        held[1].resume(returning: try shown("new"))
        try await wait("newest") { state.text == "new" }
        held[0].resume(returning: try shown("old"))
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(state.text, "new")
        state.load()
        try await wait("third") { held.count == 3 }
        state.clear()
        held[2].resume(returning: try shown("late"))
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertNil(state.shown, "nothing comes after the end")
        XCTAssertEqual(state.text, "")
        XCTAssertFalse(state.hasMoreText)
        XCTAssertTrue(state.links.items.isEmpty)
    }

    func testTypingAsksOnceItRests() async throws {
        let browser = browser()
        for text in ["r", "ri", "riv"] {
            browser.query = text
            try await Task.sleep(for: .milliseconds(40))
        }
        try await wait("titles") { !browser.suggestions.items.isEmpty }
        XCTAssertEqual(OKGMac.requests.map(\.fields), [["query": "riv"]])
        browser.query = " - "
        XCTAssertFalse(browser.suggestions.asked)
        XCTAssertNil(browser.words)
        browser.query = String(repeating: "é", count: 300)
        XCTAssertEqual(browser.words?.unicodeScalars.count, 256)
        browser.clear()
    }

    func testABusyMacIsAskedOnceMore() async throws {
        for (status, kind, asked) in [(429, "busy", 2), (409, "superseded", 4), (500, "unreadable", 1)] {
            OKGMac.reset { _ in OKGMac.refusal(status, kind) }
            let browser = browser()
            browser.start()
            try await wait(kind) { browser.types.problem != nil }
            XCTAssertEqual(OKGMac.requests.count, asked, kind)
        }
    }

    func testMorePagesAndAChangeBetweenThem() async throws {
        OKGMac.reset { request in
            switch request.fields["cursor"] {
            case nil: OKGMac.page(request, [OKGMac.river], total: 3, next: "1.a")
            case "1.a": OKGMac.page(request, [OKGMac.fern], total: 3, next: "2.b")
            default: OKGMac.refusal(409, "changed")
            }
        }
        let browser = browser()
        browser.open(type: nil)
        guard case .type(let state) = browser.steps[0] else { return XCTFail("no list") }
        let list = state.list
        try await wait("first page") { list.items.count == 1 }
        list.more()
        try await wait("second page") { list.items.count == 2 }
        XCTAssertEqual(list.items.map(\.title), ["River Stone", "Fern"])
        XCTAssertFalse(list.restarted)
        list.more()
        try await wait("begins anew") { list.restarted && list.items.count == 1 }
        XCTAssertNil(list.problem)
        XCTAssertTrue(list.hasMore)
    }

    func testAnEntryReadsItsTextAndRelationsOn() async throws {
        OKGMac.reset { request in
            if request.read == "neighbours" { return OKGMac.page(request, [OKGMac.link("grows", OKGMac.fern)], total: 2) }
            if request.fields["cursor"] == nil {
                return OKGMac.shown(request, OKGMac.river, text: "one ", end: 4, next: "4.a", links: [OKGMac.link("works_at", OKGMac.shade)], linksTotal: 2, linksNext: "1.b")
            }
            return OKGMac.shown(request, OKGMac.river, text: "two", from: 4, end: 7)
        }
        let browser = browser()
        browser.open(try sample("people/river-stone", "River Stone"))
        let state = try entry(browser.steps.last)
        try await wait("entry") { state.shown != nil }
        XCTAssertEqual(state.shown?.entry.sources.map(\.kind), ["docstore", nil])
        state.moreText()
        try await wait("text") { state.text == "one two" }
        XCTAssertFalse(state.hasMoreText)
        state.links.more()
        try await wait("relations") { state.links.items.count == 2 }
        XCTAssertEqual(OKGMac.requests.map(\.read), ["show", "show", "neighbours"])
        XCTAssertEqual(OKGMac.requests.map { $0.fields["cursor"] }, [nil, "4.a", "1.b"])
    }

    // MARK: The way

    func testTheWayIsTheSameInOneAndTwoColumns() async throws {
        let browser = browser()
        browser.open(type: "person")
        browser.open(try sample("a", "A"))
        browser.follow(try sample("b", "B"))
        browser.follow(try sample("a", "A")) // round in a circle
        XCTAssertEqual(browser.steps.count, 4)
        XCTAssertEqual(browser.listSteps.count, 1)
        XCTAssertEqual(try entry(browser.firstEntry).title, "A")
        XCTAssertEqual(browser.laterEntries.count, 2)
        let second = try entry(browser.laterEntries.first), last = try entry(browser.laterEntries.last)
        try await wait("pages") { second.shown != nil && last.shown != nil }
        browser.laterEntries = Array(browser.laterEntries.dropLast())
        XCTAssertNil(last.shown, "a page that was left is forgotten")
        XCTAssertNotNil(second.shown, "the page before is still there")
        XCTAssertEqual(browser.steps.count, 3)
        browser.open(try sample("c", "C"))
        XCTAssertEqual(browser.steps.count, 2, "another entry of the list begins anew")
        browser.listSteps = []
        XCTAssertEqual(try browser.steps.map { try entry($0).title }, ["C"], "the types beside the open entry")
    }

    func testTheWidthDecidesTheColumns() {
        XCTAssertTrue(OKGExplorer.sideBySide(700, .large))
        XCTAssertFalse(OKGExplorer.sideBySide(320, .large))
        XCTAssertFalse(OKGExplorer.sideBySide(1100, .accessibility3), "the largest texts take the whole width")
    }

    // MARK: The end

    func testAnotherAssistantBeginsEmpty() async throws {
        OKGMac.reset { request in
            if request.path.contains("/sample/") { Thread.sleep(forTimeInterval: 0.4) }
            return OKGMac.garden(request)
        }
        let first = browser()
        first.open(type: "person")
        guard case .type(let type) = first.steps[0] else { return XCTFail("no list") }
        first.open(try sample("people/river-stone", "River Stone"))
        let state = try entry(first.steps.last)
        try await wait("entry") { state.shown != nil && type.list.state == .more }
        first.query = "river"
        first.search()
        try await wait("the search is on its way") { OKGMac.requests.last?.read == "search" }
        let second = first.change(to: "second")
        try await wait("types of the second") { second.types.state == .complete }
        try await Task.sleep(for: .milliseconds(800))
        XCTAssertEqual(second.assistant, "second")
        XCTAssertTrue(second.steps.isEmpty && second.query.isEmpty)
        XCTAssertTrue(first.steps.isEmpty && first.query.isEmpty)
        XCTAssertNil(state.shown)
        XCTAssertEqual([type.list.state, first.results.state, first.suggestions.state, first.types.state], [.waiting, .waiting, .waiting, .waiting])
        XCTAssertEqual(OKGMac.requests.last?.path, "/api/console/assistants/second/okg/types")
    }

    func testTheEndOfTheSessionForgetsAll() async throws {
        let session = ExplorerSession(), browser = browser(), store = SettingsMac.store()
        SettingsMac.reset()
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let made = UIWindow(windowScene: scene)
        let picture = AvatarPicture(file: .temporaryDirectory.appending(path: "none-" + UUID().uuidString))
        made.rootViewController = UIHostingController(rootView: ExplorerSessionView(session: session) {
            PhoneSettings(store: store, assistant: "sample", picture: picture, systemSize: .large, offset: .constant(0), exploring: browser, lock: {}, close: {})
        })
        made.makeKeyAndVisible()
        window = made
        try await wait("the page reads the types") { !browser.types.items.isEmpty }
        XCTAssertEqual(OKGMac.requests.map(\.path).filter { !$0.hasSuffix("/show") }, ["/api/console/assistants/sample/okg/types"])
        browser.open(try sample("people/river-stone", "River Stone"))
        let state = try entry(browser.steps.last)
        browser.query = "river"
        try await wait("entry") { state.shown != nil }
        session.open = false
        try await wait("forgotten") { browser.steps.isEmpty }
        XCTAssertNil(state.shown)
        XCTAssertEqual(state.text, "")
        XCTAssertEqual(browser.query, "")
        XCTAssertTrue(browser.types.items.isEmpty)
        XCTAssertFalse(browser.suggestions.asked)
    }

    // MARK: Words

    func testOnlyTheWebAndMailOpenFromAnEntry() throws {
        for (link, opens) in [("https://garden.example/a", true), ("HTTP://garden.example", true), ("mailto:river@example.com", true),
                              ("trustypair://pair", false), ("tel:123", false), ("sms:123", false), ("file:///private/a", false),
                              ("javascript:alert(1)", false), ("shortcuts://run", false), ("people/ash-field", false), ("//garden.example", false)] {
            XCTAssertEqual(OKGLinks.opens(try XCTUnwrap(URL(string: link), link)), opens, link)
        }
    }

    func testPeopleStandFirst() {
        let types = ["organisation", "Person", "plant"].map { OKGTypeCount(type: $0, count: 1) }
        XCTAssertEqual(OKGBrowser.ordered(types).map(\.type), ["Person", "organisation", "plant"])
    }

    func testOnlyAssistantsWithTheRoutesAreOffered() {
        XCTAssertEqual(["sample", "cto-assistant", "a.b", "settings", "", "é"].filter(ChatAPI.offersOKG), ["sample", "cto-assistant"])
    }

    func testValuesReadAsPlainWords() throws {
        let value = #"[true, 3, 2.5, null, "", "see [[Oak Lane|the lane]] and [[Fern]]", {"b": 1, "a": ["x", "y"]}]"#
        XCTAssertEqual(try JSONDecoder().decode(OKGValue.self, from: Data(value.utf8)).plain,
                       "Yes\n3\n2.5\nEmpty\nEmpty\nsee the lane and Fern\na: x\ny\nb: 1")
        XCTAssertEqual(OKGWords.name("works_at"), "Works at")
        XCTAssertEqual(OKGSourceRow.time("last spring"), "last spring")
        XCTAssertNotEqual(OKGSourceRow.time("2026-01-02T03:04:05Z"), "2026-01-02T03:04:05Z")
    }
}
