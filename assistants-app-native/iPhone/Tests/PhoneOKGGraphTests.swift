import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// An invented entry with any number of relations, as the Mac sends them: outgoing first, at most 50 in the first answer.
enum GraphMac {
    static let names = ["Ash Field", "Wren Hollow", "Oak Lane Society", "Fern", "Moss Bank", "The Harbour Library", "Tide Clock"]
    static func title(_ at: Int) -> String { names[at % names.count] + (at < names.count ? "" : " \(at)") }

    /// Two of three point away; the fourth has no target and the fifth fits two entries.
    static func links(_ count: Int) -> [String] {
        let away = count - count / 3
        return (0..<count).map { at in
            if at == 3 { return OKGMac.link("grows", nil, state: "unresolved", to: "Glass House") }
            if at == 4 { return OKGMac.link("grows", nil, state: "ambiguous", to: "Ash", candidates: [OKGMac.entry("people/ash-field", "Ash Field", "person"), OKGMac.fern], total: 12) }
            let label = at < 2 ? "works_at" : at < away ? "grows" : at == away ? "looked_after_by" : "mentions"
            return OKGMac.link(label, OKGMac.entry("things/number-\(at)", title(at), at.isMultiple(of: 2) ? "person" : "plant"), direction: at < away ? "out" : "in")
        }
    }

    static func answer(_ count: Int) -> OKGMac.Answer {
        { request in
            let all = links(count)
            if request.read == "neighbours" { return OKGMac.page(request, Array(all.dropFirst(50)), total: count) }
            guard request.read == "show" else { return OKGMac.garden(request) }
            let entry = request.fields["id"] == "plants/fern" ? OKGMac.fern : OKGMac.river
            return OKGMac.shown(request, entry, text: "A garden.", links: Array(all.prefix(50)), linksTotal: count, linksNext: count > 50 ? "50.a" : nil)
        }
    }

    static func decoded(_ links: [String]) throws -> [OKGLink] { try JSONDecoder().decode([OKGLink].self, from: Data("[\(links.joined(separator: ","))]".utf8)) }
    static func entry(_ json: String) throws -> OKGEntry { try JSONDecoder().decode(OKGEntry.self, from: Data(json.utf8)) }
}

/// One read that waits for the test.
@MainActor private final class HeldRead {
    var waiting: CheckedContinuation<Int, any Error>?
    func read() async throws -> Int { try await withCheckedThrowingContinuation { waiting = $0 } }
}

/// Why: the graph is a second view of an entry's relations, so it must not show less, others or older ones than the list says (#14439).
/// What: what is drawn and where the arrows stand, the way through the entries, and what is left after a change, a lock or a refusal.
/// Test: this file. The look is judged from `PhoneOKGGraphPictureTests`; VoiceOver needs a hand check.
@MainActor final class PhoneOKGGraphTests: XCTestCase {
    override func setUp() async throws { OKGMac.reset() }

    private func wait(_ what: String, until done: () -> Bool) async throws {
        for _ in 0..<100 where !done() { try await Task.sleep(for: .milliseconds(50)) }
        XCTAssertTrue(done(), what)
    }

    private func state(_ step: OKGStep?) throws -> OKGEntryState {
        guard case .entry(let state) = try XCTUnwrap(step) else { throw ChatError("This step is no entry.") }
        return state
    }

    private func graph(_ browser: OKGBrowser, _ state: OKGEntryState) -> OKGGraph? {
        if OKGEntryPage.showing(browser, state) == .graph, case .graph(let graph) = OKGGraphPage.content(browser, state) { graph } else { nil }
    }

    /// A browser with River Stone open as a graph.
    private func open(session: ChatStore? = nil) async throws -> (browser: OKGBrowser, river: OKGEntryState) {
        let browser = OKGBrowser(api: PhoneOKGTests.api(), assistant: "sample", session: session)
        browser.open(try GraphMac.entry(OKGMac.river))
        browser.graph = true
        let river = try state(browser.steps.last)
        try await wait("the graph") { graph(browser, river) != nil }
        return (browser, river)
    }

    // MARK: 1, relations and directions

    func testTheGraphHoldsEveryRelationWithItsLabelAndDirection() async throws {
        OKGMac.reset(GraphMac.answer(8))
        let (browser, river) = try await open()
        let graph = try XCTUnwrap(graph(browser, river))
        XCTAssertEqual(graph.outgoing.map(\.label), ["works_at", "grows"])
        XCTAssertEqual(graph.incoming.map(\.label), ["looked_after_by", "mentions"])
        XCTAssertEqual(graph.groups.map(\.nodes.count), [2, 4, 1, 1])
        XCTAssertEqual(Set(graph.groups.flatMap(\.nodes).map(\.link)), Set(river.links.items))
        XCTAssertNil(graph.hiddenText)
    }

    /// The same label can go both ways.
    func testOneLabelInBothDirectionsIsTwoGroups() throws {
        let links = try GraphMac.decoded([OKGMac.link("knows", OKGMac.fern), OKGMac.link("knows", OKGMac.fern, direction: "in")])
        let graph = OKGGraph(links, total: 2)
        XCTAssertEqual([graph.outgoing.count, graph.incoming.count], [1, 1])
        XCTAssertEqual(Set(graph.groups.map(\.id)).count, 2)
    }

    func testEveryArrowPointsWhereTheRelationPoints() throws {
        let links = try GraphMac.decoded([OKGMac.link("grows", OKGMac.fern), OKGMac.link("mentions", OKGMac.shade, direction: "in")])
        let graph = OKGGraph(links, total: 2)
        let centre = CGRect(x: 300, y: 100, width: 200, height: 60)
        let away = CGRect(x: 550, y: 100, width: 90, height: 30), fern = CGRect(x: 574, y: 140, width: 150, height: 50)
        let here = CGRect(x: 160, y: 100, width: 90, height: 30), shade = CGRect(x: 50, y: 140, width: 176, height: 50)
        let wide = OKGWire.all(graph, [.centre: centre, .group("out grows"): away, .node(0): fern, .group("in mentions"): here, .node(1): shade], wide: true)
        XCTAssertEqual(wide.map(\.tip), [CGPoint(x: 550, y: 115), CGPoint(x: 574, y: 165), CGPoint(x: 300, y: 130), CGPoint(x: 240, y: 130)])
        XCTAssertEqual(wide.map(\.heading), [CGVector(dx: 1, dy: 0), CGVector(dx: 1, dy: 0), CGVector(dx: 1, dy: 0), CGVector(dx: 0, dy: -1)])

        let top = CGRect(x: 0, y: 0, width: 300, height: 60)
        let first = CGRect(x: 40, y: 100, width: 90, height: 30), second = CGRect(x: 40, y: 240, width: 90, height: 30)
        let one = CGRect(x: 64, y: 140, width: 236, height: 50), two = CGRect(x: 64, y: 280, width: 236, height: 50)
        let upright = OKGWire.all(graph, [.centre: top, .group("out grows"): first, .node(0): one, .group("in mentions"): second, .node(1): two], wide: false)
        XCTAssertEqual(upright.map(\.tip), [CGPoint(x: 40, y: 115), CGPoint(x: 64, y: 165), CGPoint(x: 8, y: 60), CGPoint(x: 50, y: 270)])
        XCTAssertEqual(upright.map(\.heading.dy), [0, 0, -1, -1], "to the entry for one, to the centre for the other")
    }

    func testVoiceOverHearsRelationDirectionAndEntry() throws {
        let links = try GraphMac.decoded([OKGMac.link("works_at", OKGMac.shade), OKGMac.link("grows", OKGMac.fern, direction: "in")])
        XCTAssertEqual(links[0].spoken, "\(OKGWords.name("works_at")), to The Shade Garden, \(OKGWords.type("organisation"))")
        XCTAssertEqual(links[1].spoken, "\(OKGWords.name("grows")), from Fern, \(OKGWords.type("plant"))")
    }

    func testThreeColumnsOnlyWhereTheyFit() {
        XCTAssertTrue(OKGGraphPage.wide(860, .large))
        XCTAssertFalse(OKGGraphPage.wide(402, .large))
        XCTAssertFalse(OKGGraphPage.wide(500, .large), "beside the list on an upright iPad")
        XCTAssertFalse(OKGGraphPage.wide(1180, .accessibility1))
    }

    // MARK: 2, the way

    func testATappedEntryIsTheCentreAndBackReturnsToTheOneBefore() async throws {
        OKGMac.reset(GraphMac.answer(8))
        let (browser, river) = try await open()
        let before = try XCTUnwrap(graph(browser, river))
        browser.follow(try GraphMac.entry(OKGMac.fern))
        let fern = try state(browser.steps.last)
        try await wait("Fern") { graph(browser, fern) != nil }
        XCTAssertEqual(fern.shown?.entry.title, "Fern")
        XCTAssertTrue(browser.graph, "the next entry is a graph too")
        let asked = OKGMac.requests.count
        browser.steps.removeLast()
        XCTAssertEqual(try state(browser.steps.last).shown?.entry.title, "River Stone")
        XCTAssertEqual(graph(browser, river), before)
        XCTAssertEqual(OKGMac.requests.count, asked, "it is there at once")
        XCTAssertEqual(OKGGraphPage.content(browser, fern), .nothing)
    }

    // MARK: 3, only this assistant, and nothing that is over

    /// The reads go on after they were ended, as an answer does that had already arrived.
    func testNoLateAnswerComesAfterAnAssistantChange() async throws {
        var shows: [CheckedContinuation<OKGShown, any Error>] = [], pages: [CheckedContinuation<OKGPage<OKGLink>, any Error>] = []
        let request = OKGMac.Request(path: "/api/console/assistants/sample/okg/show", fields: [:], raw: "", headers: [:])
        let shown = try JSONDecoder().decode(OKGShown.self, from: Data(GraphMac.answer(60)(request).body.utf8))
        let page = OKGPage<OKGLink>(version: 1, command: "neighbours", instance: "sample", skipped: .init(total: 0), total: 60, next_cursor: nil, items: shown.links.items)
        func held() throws -> OKGEntryState {
            OKGEntryState(try GraphMac.entry(OKGMac.river)) { _ in try await withCheckedThrowingContinuation { shows.append($0) } }
                relations: { _ in try await withCheckedThrowingContinuation { pages.append($0) } }
        }
        let browser = OKGBrowser(api: PhoneOKGTests.api(), assistant: "sample", session: nil)
        let drawn = try held(), waiting = try held()
        browser.steps = [.entry(drawn), .entry(waiting)]
        drawn.load()
        try await wait("the first read") { shows.count == 1 }
        shows[0].resume(returning: shown)
        try await wait("a graph") { graph(browser, drawn) != nil }
        drawn.links.more()
        waiting.load()
        try await wait("two reads on their way") { shows.count == 2 && pages.count == 1 }

        let other = browser.change(to: "second")
        XCTAssertEqual(OKGGraphPage.content(browser, drawn), .nothing, "at once")
        shows[1].resume(returning: shown)
        pages[0].resume(returning: page)
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(OKGGraphPage.content(browser, drawn), .nothing, "a late page of relations")
        XCTAssertEqual(OKGGraphPage.content(browser, waiting), .nothing, "a late entry")
        XCTAssertTrue(other.steps.isEmpty && !other.graph)
        other.open(try GraphMac.entry(OKGMac.fern))
        try await wait("the other assistant") { OKGMac.requests.contains { $0.read == "show" } }
        XCTAssertTrue(OKGMac.requests.allSatisfy { $0.path.contains("/second/") })
        other.clear()
    }

    func testTheEndOfTheSessionLeavesNoGraph() async throws {
        SettingsMac.reset()
        let store = SettingsMac.store()
        let (browser, river) = try await open(session: store)
        store.close()
        XCTAssertTrue(browser.ended)
        XCTAssertEqual(OKGGraphPage.content(browser, river), .nothing)
    }

    /// Also the entries before it, which stay in memory for the way back.
    func testARefusedReadLeavesNothingOfAnEntry() async throws {
        for (view, status, kind, problem) in [("the graph", 403, "okg_off", .off), ("the list", 403, "okg_off", .off), ("the list", 401, "session", .session)] as [(String, Int, String, OKGProblem)] {
            OKGMac.reset(GraphMac.answer(60))
            let (browser, river) = try await open()
            browser.graph = view == "the graph"
            XCTAssertEqual(OKGEntryPage.title(browser, river), "River Stone")
            OKGMac.reset { _ in OKGMac.refusal(status, kind) }
            browser.follow(try GraphMac.entry(OKGMac.fern))
            let fern = try state(browser.steps.last)
            try await wait("the read ends") { fern.problem == problem }
            XCTAssertEqual(OKGEntryPage.showing(browser, fern), .refused(problem), view)
            browser.steps.removeLast()
            XCTAssertEqual(OKGEntryPage.showing(browser, river), .refused(problem), "back, " + view)
            browser.graph.toggle()
            XCTAssertEqual(OKGEntryPage.showing(browser, river), .refused(problem), "the other view")
            XCTAssertEqual(OKGEntryPage.title(browser, river), "Entry")
            OKGMac.reset(GraphMac.answer(60))
            river.load()
            try await wait("the entry again") { OKGEntryPage.showing(browser, river) == (browser.graph ? .graph : .list) }
            browser.clear()
        }
    }

    func testAFailedConnectionHidesNothingThatWasRead() async throws {
        OKGMac.reset(GraphMac.answer(60))
        let (browser, river) = try await open()
        let before = try XCTUnwrap(graph(browser, river))
        OKGMac.reset { _ in OKGMac.refusal(0, nil) }
        river.links.more()
        try await wait("the read ends") { river.links.problem == .unreachable }
        XCTAssertEqual(graph(browser, river), before, "the graph stays")
        browser.graph = false
        XCTAssertEqual(OKGEntryPage.showing(browser, river), .list)
        XCTAssertEqual(river.links.items.count, 50)
        XCTAssertEqual(river.text, "A garden.")
    }

    func testALateAnswerDoesNotTakeARefusalBack() async throws {
        let refusal = OKGRefusal(), held = HeldRead()
        let early = Task { try await refusal.noting(held.read) }
        try await wait("the early read") { held.waiting != nil }
        do { _ = try await refusal.noting { () async throws -> Int in throw OKGProblem.off } } catch {}
        XCTAssertEqual(refusal.problem, .off)
        held.waiting?.resume(returning: 1)
        _ = try await early.value
        XCTAssertEqual(refusal.problem, .off, "that read began before the switch was off")
        _ = try await refusal.noting { 2 }
        XCTAssertNil(refusal.problem)
    }

    // MARK: 4, many relations

    func testManyRelationsAreCountedAndAllAreInTheList() async throws {
        for (count, drawn, text) in [(1, 1, nil), (8, 8, nil), (30, 24, "24 relations are drawn. 6 more are not drawn."),
                                     (400, 24, "24 relations are drawn. 376 more are not drawn.")] as [(Int, Int, String?)] {
            OKGMac.reset(GraphMac.answer(count))
            let (browser, river) = try await open()
            let first = try XCTUnwrap(graph(browser, river))
            XCTAssertEqual(first.drawn, drawn, "\(count)")
            XCTAssertEqual(first.hiddenText, text, "\(count)")
            if count == 400 {
                XCTAssertTrue(first.incoming.isEmpty, "they are on the next page")
                river.links.more()
                try await wait("the rest") { !river.links.loading }
                let whole = try XCTUnwrap(graph(browser, river))
                XCTAssertEqual(whole.incoming.count, 2)
                XCTAssertEqual(whole.hiddenText, text)
            }
            XCTAssertEqual(river.links.items.count, count, "the list has them all")
            browser.clear()
        }
    }

    func testALargeGroupLeavesRoomForASmallOne() throws {
        let many = (0..<200).map { OKGMac.link("grows", OKGMac.entry("plants/number-\($0)", "Plant \($0)", "plant")) }
        let graph = OKGGraph(try GraphMac.decoded(many + [OKGMac.link("works_at", OKGMac.shade), OKGMac.link("mentions", OKGMac.fern, direction: "in")]), total: 202)
        XCTAssertEqual(graph.groups.map(\.nodes.count), [22, 1, 1])
        XCTAssertEqual(graph.hidden, 178)
    }

    func testManyLabelsOfOneDirectionLeaveRoomForTheOther() throws {
        let away = (0..<30).map { OKGMac.link("label_\($0)", OKGMac.fern) }, here = (0..<30).map { OKGMac.link("label_\($0)", OKGMac.shade, direction: "in") }
        let one = OKGGraph(try GraphMac.decoded(away + [here[0]]), total: 31)
        XCTAssertEqual([one.outgoing.count, one.incoming.count], [23, 1], "both directions are seen")
        let both = OKGGraph(try GraphMac.decoded(away + here), total: 60)
        XCTAssertEqual([both.outgoing.count, both.incoming.count, both.hidden], [12, 12, 36])
    }

    func testAMissingTargetIsSaidAsInTheList() throws {
        let links = try GraphMac.decoded(GraphMac.links(8))
        XCTAssertEqual(links[3].missing, "There is no entry with this name.")
        XCTAssertEqual(links[4].missing, "12 entries have this name")
        XCTAssertNil(links[0].missing)
        XCTAssertTrue(links[3].spoken.contains("Glass House, There is no entry with this name."), links[3].spoken)
        XCTAssertEqual(OKGGraph(links, total: 8).drawn, 8, "they are drawn too")
    }
}
