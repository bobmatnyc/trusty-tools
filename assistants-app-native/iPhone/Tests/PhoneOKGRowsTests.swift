import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// A `ForEach` over indices, with the closure that SwiftUI calls for a row.
@MainActor private protocol IndexRows {
    var data: Range<Int> { get }
    func row(_ index: Int) -> Any
}

extension ForEach: IndexRows where Data == Range<Int> {
    func row(_ index: Int) -> Any { content(index) }
}

/// A `GeometryReader`: what it holds needs a place.
@MainActor private protocol Placed {
    func placed(_ area: GeometryProxy) -> Any
}

extension GeometryReader: Placed {
    func placed(_ area: GeometryProxy) -> Any { content(area) }
}

/// Why: SwiftUI can ask for an old row once more after a list got shorter; an index into the list itself then ends the app
/// (#14422). When SwiftUI does so is its own choice, so a drawn page does not show the mistake each time.
/// What: takes the row closures out of the app's own pages, makes the list shorter through a read, then asks for the old rows
/// as SwiftUI would. The new first item differs, so a live index fails at row 0, before an index that is out of range.
/// Test: this file.
@MainActor final class PhoneOKGRowsTests: PictureCase {
    override func setUp() async throws { OKGMac.reset() }

    private func wait(_ what: String, until done: () -> Bool) async throws {
        for _ in 0..<100 where !done() { try await Task.sleep(for: .milliseconds(50)) }
        guard done() else { throw ChatError("Not reached: " + what) }
    }

    /// The outermost values of a kind in a view. Only the Explorer's own views are opened; SwiftUI's have no body to call.
    private func found<Kind>(_ kind: Kind.Type, in value: Any) -> [Kind] {
        if let one = value as? Kind { return [one] }
        if type(of: value) is AnyClass { return [] }
        let inside = Mirror(reflecting: value).children.flatMap { found(kind, in: $0.value) }
        guard inside.isEmpty, String(describing: type(of: value)).hasPrefix("OKG"), let view = value as? any View else { return inside }
        return found(kind, in: view.body)
    }

    /// The one list of the page that shows exactly these items.
    private func rows<Item: Equatable>(showing items: [Item], in page: Any) throws -> any IndexRows {
        let all = found((any IndexRows).self, in: page).filter { rows in
            rows.data == items.indices && items.indices.allSatisfy { found(Item.self, in: rows.row($0)).first == items[$0] }
        }
        XCTAssertEqual(all.count, 1, "lists that show the items")
        return try XCTUnwrap(all.first)
    }

    /// Stops at the first wrong row: with a live index the next one would end the test process.
    private func assertOldRows<Item: Equatable>(_ rows: any IndexRows, show items: [Item]) {
        for index in items.indices {
            guard found(Item.self, in: rows.row(index)).first == items[index] else {
                return XCTFail("The old row \(index) reads the list as it is now.")
            }
        }
    }

    /// `OKGRows`, through the results of a search.
    func testOldRowsOfTheBrowserKeepTheirItems() async throws {
        var area: GeometryProxy?
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        let made = UIWindow(windowScene: scene)
        made.rootViewController = UIHostingController(rootView: GeometryReader { one in Color.clear.onAppear { area = one } })
        made.makeKeyAndVisible()
        window = made
        try await wait("a place") { area != nil }

        let browser = OKGBrowser(api: PhoneOKGTests.api(), assistant: "sample", session: nil)
        browser.query = "river"
        browser.search()
        try await wait("the results") { browser.results.state == .complete }
        let before = browser.results.items.map(\.entry)
        XCTAssertEqual(before.map(\.title), ["River Stone", "Fern"])
        let explorer = OKGExplorer(assistants: ["sample"], browser: browser, back: {}, close: {})
        let columns = try XCTUnwrap(found((any Placed).self, in: explorer).first)
        let rows = try rows(showing: before, in: columns.placed(try XCTUnwrap(area)))

        OKGMac.reset { request in OKGMac.page(request, [OKGMac.fern]) }
        browser.search()
        try await wait("fewer results") { browser.results.items.map(\.entry.title) == ["Fern"] }
        assertOldRows(rows, show: before)
    }

    /// `OKGEntryPage`, through its relations.
    func testOldRowsOfTheRelationsKeepTheirItems() async throws {
        let browser = OKGBrowser(api: PhoneOKGTests.api(), assistant: "sample", session: nil)
        browser.open(try JSONDecoder().decode(OKGEntry.self, from: Data(OKGMac.river.utf8)))
        guard case .entry(let entry) = browser.steps.last else { throw ChatError("This step is no entry.") }
        try await wait("the entry") { entry.shown != nil }
        let before = entry.links.items
        XCTAssertEqual(before.map(\.label), ["works_at", "grows", "knows", "lives_in"])
        let rows = try rows(showing: before, in: OKGEntryPage(browser: browser, state: entry))

        OKGMac.reset { request in
            request.fields["cursor"] == nil ? OKGMac.page(request, [OKGMac.link("grows", OKGMac.fern)]) : OKGMac.refusal(409, "changed")
        }
        entry.links.more()
        try await wait("fewer relations") { entry.links.restarted && entry.links.items.map(\.label) == ["grows"] }
        assertOldRows(rows, show: before)
    }
}
