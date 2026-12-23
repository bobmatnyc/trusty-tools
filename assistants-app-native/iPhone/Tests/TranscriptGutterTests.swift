import XCTest
@testable import Trusty

/// #13125: the phone transcript gutter follows the web chat's `clamp(24px, 7vw, 32px)` from #13126.
final class TranscriptGutterTests: XCTestCase {
    func testTheGutterGrowsFrom24To32WithTheWindowWidth() {
        let cases: [(width: CGFloat, gutter: CGFloat)] = [
            (0, 24), (320, 24), (390, 27.3), (430, 30.1), (457, 31.99), (480, 32), (932, 32),
        ]
        for (width, gutter) in cases {
            XCTAssertEqual(TranscriptGutter.width(for: width), gutter, accuracy: 0.01, "width \(width)")
        }
    }

    func testEveryPhoneWidthIsWiderThanTheOld22PointGutter() {
        for width in stride(from: CGFloat(320), through: 440, by: 10) {
            XCTAssertGreaterThan(TranscriptGutter.width(for: width), 22, "width \(width)")
        }
    }
}
