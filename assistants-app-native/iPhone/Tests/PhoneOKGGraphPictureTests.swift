import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// Why: whether 1, 8, 30 or 400 relations can be read is judged from pictures (#14439).
/// What: the real Explorer page as a graph with invented entries, a stub gateway, and nothing wider than its place.
/// Test: this file fails when a picture is one flat colour or the graph is wider than the page. It does not judge the look.
@MainActor final class PhoneOKGGraphPictureTests: PictureCase {
    private func picture(_ count: Int, _ place: Place, _ look: Look) async throws {
        SettingsMac.reset()
        OKGMac.reset(GraphMac.answer(count))
        let name = "graph-\(count)-\(place.name)-\(look.name)"
        let browser = OKGBrowser(api: PhoneOKGTests.api(), assistant: "sample", session: nil)
        browser.graph = true
        browser.open(try GraphMac.entry(OKGMac.river))
        _ = try await show(PhoneSettings(store: SettingsMac.store(), assistant: "sample", picture: AvatarPicture(file: .temporaryDirectory.appending(path: "none.jpg")),
                                         systemSize: look.size, offset: .constant(0), exploring: browser, lock: {}, close: {}), place, look)
        guard case .entry(let state)? = browser.steps.last, case .graph = OKGGraphPage.content(browser, state) else { return XCTFail(name + " has no graph") }
        for view in scrolls(in: try XCTUnwrap(window)) where view.bounds.width > 0 { XCTAssertLessThanOrEqual(view.contentSize.width, view.bounds.width + 1, name + " is too wide") }
        try save("okg-" + name)
    }

    private func scrolls(in view: UIView) -> [UIScrollView] {
        view.subviews.flatMap { ((($0 as? UIScrollView).map { [$0] }) ?? []) + scrolls(in: $0) }
    }

    func testTheFourSizes() async throws {
        for place in Self.places {
            for look in Self.looks {
                for count in [1, 8, 30, 400] { try await picture(count, place, look) }
            }
        }
    }

    /// The end of the graph too, in one high window.
    func testTheWholeGraph() async throws {
        let place = Place(name: "whole", size: CGSize(width: Self.isPad ? 1180 : 402, height: 2600))
        for look in Self.looks {
            for count in [8, 30] { try await picture(count, place, look) }
        }
    }
}
