import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

@MainActor @Observable private final class Model { var height: CGFloat = 920 }

@MainActor final class TranscriptScrollTests: XCTestCase {
    func testRailHeightUsesScrollableDistanceAndCapsAtHalfTheViewport() {
        func rail(_ height: CGFloat) -> CGFloat { TranscriptLayout(height: height, viewport: 400).railHeight }
        XCTAssertEqual(rail(799), 0)
        XCTAssertEqual(rail(800), 50)
        XCTAssertEqual(rail(1200), 100)
        XCTAssertEqual(rail(2000), 200)
        XCTAssertEqual(rail(8000), 200)
    }

    func testIndicatorTracksVisibleRangeAndClampsBounce() {
        XCTAssertNil(TranscriptLayout(top: 0, height: 100, viewport: 200).visibleFraction)
        XCTAssertEqual(TranscriptLayout(top: 20, height: 1000, viewport: 200).visibleFraction, 0...0.2)
        XCTAssertEqual(TranscriptLayout(top: -400, height: 1000, viewport: 200).visibleFraction, 0.4...0.6)
        XCTAssertEqual(TranscriptLayout(top: -900, height: 1000, viewport: 200).visibleFraction, 0.8...1)
        XCTAssertEqual(ChatColumn(referenceWidth: 720, minimumInset: 16).contentWidth(in: 1080), 900)
    }

    /// #14098: a send resumes following even after a scroll up; the turn's end does not.
    func testASendResumesFollowingAndTheTurnEndDoesNot() {
        let t0 = ContinuousClock.now
        XCTAssertTrue(TranscriptFollow.resumesOnSend(from: nil, to: t0))
        XCTAssertTrue(TranscriptFollow.resumesOnSend(from: t0, to: t0 + .seconds(1)))
        XCTAssertFalse(TranscriptFollow.resumesOnSend(from: t0, to: nil))
        XCTAssertFalse(TranscriptFollow.resumesOnSend(from: t0, to: t0))
    }

    func testOnlyAMoveUpWithoutAResizeIsAScrollBack() {
        let old = TranscriptLayout(top: -500, height: 1200, viewport: 300)
        func back(_ top: CGFloat, _ height: CGFloat = 1200, _ viewport: CGFloat = 300) -> Bool {
            TranscriptLayout(top: top, height: height, viewport: viewport).scrolledBack(from: old)
        }
        XCTAssertTrue(back(-400), "toward older rows")
        XCTAssertFalse(back(-600), "toward the end")
        XCTAssertFalse(back(-500))
        XCTAssertFalse(back(-400, 1100), "a reply got shorter")
        XCTAssertFalse(back(-400, 1200, 400), "the keyboard went away")
    }

    func testGrowthAndResizeOnlyFollowWhilePinned() {
        var state = TranscriptFollow()
        func update(_ top: CGFloat, _ height: CGFloat, _ viewport: CGFloat = 300) -> Bool {
            state.update(.init(top: top, height: height, viewport: viewport))
        }
        XCTAssertTrue(update(0, 800))
        XCTAssertFalse(update(-500, 800))
        XCTAssertTrue(update(-500, 950))
        XCTAssertFalse(update(-650, 950))
        XCTAssertFalse(update(-570, 950))
        XCTAssertFalse(state.following)
        XCTAssertFalse(update(-570, 1200))
        XCTAssertFalse(update(-570, 1200, 250))
        XCTAssertFalse(state.following)
        state.resume()
        XCTAssertFalse(update(-950, 1200, 250))
        XCTAssertTrue(update(-950, 1300, 250))
        XCTAssertFalse(update(-1050, 1300, 250))
        XCTAssertFalse(update(-900, 1300, 250))
        XCTAssertFalse(update(-1050, 1300, 250))
        XCTAssertTrue(state.following)
    }

    func testRealScrollViewRetainsReadingPositionDuringGrowth() async throws {
        let model = Model()
        struct Fixture: View {
            let model: Model
            var body: some View {
                TranscriptScroll { Text("Growing reply").frame(height: model.height) }
            }
        }
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 450, height: 300),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        let host = NSHostingView(rootView: Fixture(model: model))
        window.contentView = host
        window.alphaValue = 0
        window.orderBack(nil)
        defer { window.orderOut(nil) }
        func settle() async throws {
            host.layoutSubtreeIfNeeded()
            try await Task.sleep(for: .milliseconds(180))
        }
        func findScroll(_ view: NSView) -> NSScrollView? {
            if let scroll = view as? NSScrollView { return scroll }
            return view.subviews.compactMap { findScroll($0) }.first
        }
        try await settle()
        let scroll = try XCTUnwrap(findScroll(host))
        func gap() -> CGFloat { scroll.documentView!.bounds.height - scroll.documentVisibleRect.maxY }
        XCTAssertLessThan(abs(gap()), 5)
        model.height += 170
        try await settle()
        XCTAssertLessThan(abs(gap()), 5)
        let clip = scroll.contentView
        var origin = clip.bounds.origin
        origin.y -= 140
        clip.scroll(to: origin)
        scroll.reflectScrolledClipView(clip)
        try await settle()
        let paused = clip.bounds.origin.y
        model.height += 220
        try await settle()
        XCTAssertEqual(clip.bounds.origin.y, paused, accuracy: 2)
        XCTAssertGreaterThan(gap(), 300)
    }
}
