import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// Why: #13125 needs rendered evidence of the native transcript gutters, not only the formula.
/// What: renders one fixture reply through `PhoneMessage` at phone and iPad widths, writes PNGs, checks the ink stays inside the gutters.
/// Test: `testTheTranscriptRendersInsideItsGutterAtPhoneAndIPadWidths`.
@MainActor final class TranscriptGutterSnapshotTests: XCTestCase {
    private static let reply = """
    The transcript gutter follows the web chat: seven percent of the window width, held between 24 and 32 points.

    - Phones narrower than 343 points keep the 24 point minimum.
    - Wider phones grow toward 32 points.
      - Lists and code move with the paragraph text.

    ```swift
    let gutter = TranscriptGutter.width(for: windowWidth) // one long line that must wrap inside the column and never run into the right gutter: abcdefghijklmnopqrstuvwxyz0123456789
    ```
    """

    private struct Case {
        let name: String
        let width: CGFloat
        let sizeClass: UserInterfaceSizeClass
        let inset: CGFloat
    }

    private static let scale: CGFloat = 2

    func testTheTranscriptRendersInsideItsGutterAtPhoneAndIPadWidths() throws {
        // #13125: native gutter evidence
        let expected: [CGFloat: CGFloat] = [320: 24, 375: 26.25, 390: 27.3]
        for (width, gutter) in expected {
            XCTAssertEqual(TranscriptGutter.width(for: width), gutter, accuracy: 0.01, "width \(width)")
        }
        let cases = [
            Case(name: "phone-390-compact", width: 390, sizeClass: .compact, inset: TranscriptGutter.width(for: 390)),
            Case(name: "phone-320-compact", width: 320, sizeClass: .compact, inset: TranscriptGutter.width(for: 320)),
            Case(name: "phone-375-compact", width: 375, sizeClass: .compact, inset: TranscriptGutter.width(for: 375)),
            Case(name: "ipad-820-regular", width: 820, sizeClass: .regular, inset: 64),
        ]
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("ta-gutter-snapshots", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)

        for item in cases {
            let renderer = ImageRenderer(content: transcript(width: item.width, sizeClass: item.sizeClass))
            renderer.proposedSize = ProposedViewSize(width: item.width, height: nil)
            renderer.scale = Self.scale
            let image = try XCTUnwrap(renderer.uiImage, item.name)
            let png = try XCTUnwrap(image.pngData(), item.name)
            try png.write(to: directory.appendingPathComponent(item.name + ".png"))
            let attachment = XCTAttachment(image: image)
            attachment.name = item.name
            attachment.lifetime = .keepAlways
            add(attachment)

            XCTAssertEqual(image.size.width, item.width, accuracy: 0.5, item.name)
            XCTAssertGreaterThan(image.size.height, 0, item.name)
            let ink = try XCTUnwrap(inkColumns(try XCTUnwrap(image.cgImage, item.name)), "\(item.name): no ink")
            let left = item.inset * Self.scale
            let right = (item.width - item.inset) * Self.scale
            XCTAssertGreaterThanOrEqual(CGFloat(ink.lowerBound), left.rounded(.down), "\(item.name): ink inside the left gutter")
            XCTAssertLessThanOrEqual(CGFloat(ink.lowerBound), left + 4 * Self.scale, "\(item.name): text starts at the gutter")
            XCTAssertLessThan(CGFloat(ink.upperBound), right.rounded(.up), "\(item.name): ink inside the right gutter")
        }
    }

    /// The open-thread transcript column of `PhoneChat`; its `chatColumn` is private and picks the branch by device idiom.
    @ViewBuilder
    private func transcript(width: CGFloat, sizeClass: UserInterfaceSizeClass) -> some View {
        let row = PhoneMessage(message: Message(id: "fixture-reply", fromUser: false, text: Self.reply),
                               streaming: false, canBranch: false, branch: {})
        Group {
            if sizeClass == .regular {
                row.frame(maxWidth: 960).padding(.horizontal, 64).frame(maxWidth: .infinity)
            } else {
                ChatColumn(referenceWidth: 820) { row.padding(.horizontal, TranscriptGutter.width(for: width)) }
            }
        }
        .padding(.vertical, 24)
        .frame(width: width)
        .background(Color.white)
        .environment(\.horizontalSizeClass, sizeClass)
        .environment(\.colorScheme, .light)
    }

    /// The leftmost and rightmost pixel columns holding dark ink, or nil for a blank image.
    private func inkColumns(_ image: CGImage) -> ClosedRange<Int>? {
        let width = image.width, height = image.height
        var pixels = [UInt8](repeating: 255, count: width * height * 4)
        let drawn = pixels.withUnsafeMutableBytes { buffer -> Bool in
            guard let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                          bytesPerRow: width * 4, space: CGColorSpaceCreateDeviceRGB(),
                                          bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        guard drawn else { return nil }
        var low = Int.max, high = -1
        for y in 0..<height {
            for x in 0..<width {
                let i = (y * width + x) * 4
                if pixels[i] < 200 || pixels[i + 1] < 200 || pixels[i + 2] < 200 {
                    low = min(low, x)
                    high = max(high, x)
                }
            }
        }
        return high >= low ? low...high : nil
    }
}
