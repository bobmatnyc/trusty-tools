import SwiftUI
import UIKit
import XCTest
@testable import Trusty

/// Why: #13695 replaces the header mark; the issue needs rendered evidence at both sizes.
/// What: renders the header row (24 pt mark) and the welcome mark (58 pt), writes PNGs, checks size and the orange bubble fill.
/// Test: `testTheMarkRendersAtHeaderAndWelcomeSizes`.
@MainActor final class TrustyMarkSnapshotTests: XCTestCase {
    func testTheMarkRendersAtHeaderAndWelcomeSizes() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("ta-mark-snapshots", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        for size: CGFloat in [24, 58] {
            let renderer = ImageRenderer(content: TrustyMark(size: size))
            renderer.scale = 3
            let image = try XCTUnwrap(renderer.uiImage, "\(size) pt")
            XCTAssertEqual(image.size.width, size, accuracy: 0.5)
            XCTAssertEqual(image.size.height, size, accuracy: 0.5)
            let centre = try XCTUnwrap(pixel(try XCTUnwrap(image.cgImage), x: 0.5, y: 0.75), "\(size) pt: unreadable")
            // Below the smile is bubble fill: red channel well above blue.
            XCTAssertGreaterThan(Int(centre.r), Int(centre.b) + 80, "\(size) pt: bubble is not orange")
            // The bubble ends at y = 43/48 under its centre; the old waveform tile filled this pixel.
            let below = try XCTUnwrap(pixel(try XCTUnwrap(image.cgImage), x: 0.5, y: 0.97), "\(size) pt: unreadable")
            XCTAssertLessThan(Int(below.r), 40, "\(size) pt: mark is not the speech bubble")
        }
        // Header row and welcome block, as composed in TrustyPhone.swift and PhoneRoot.swift.
        let scenes: [(String, AnyView)] = [
            ("header-24", AnyView(HStack(spacing: 8) {
                TrustyMark(size: 24)
                Text("izzie").font(.system(.headline, design: .serif, weight: .semibold))
                Image(systemName: "chevron.down").font(.caption2)
            }.frame(minHeight: 44).padding(.horizontal, 12))),
            ("welcome-58", AnyView(VStack(spacing: 20) {
                TrustyMark(size: 58)
                Text("Trusty").font(.system(.largeTitle, design: .serif, weight: .medium))
            }.padding(24))),
        ]
        for (name, view) in scenes {
            let renderer = ImageRenderer(content: view.background(Color.white).environment(\.colorScheme, .light))
            renderer.scale = 3
            let png = try XCTUnwrap(renderer.uiImage?.pngData(), name)
            try png.write(to: directory.appendingPathComponent(name + ".png"))
        }
        print("ta-mark-snapshots: \(directory.path)")
    }

    /// RGBA of the pixel at a fractional position, or nil when the image cannot be drawn.
    private func pixel(_ image: CGImage, x: CGFloat, y: CGFloat) -> (r: UInt8, g: UInt8, b: UInt8)? {
        let width = image.width, height = image.height
        var pixels = [UInt8](repeating: 0, count: width * height * 4)
        let drawn = pixels.withUnsafeMutableBytes { buffer -> Bool in
            guard let context = CGContext(data: buffer.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                          bytesPerRow: width * 4, space: CGColorSpaceCreateDeviceRGB(),
                                          bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        guard drawn else { return nil }
        // The bitmap buffer stores the top row first.
        let i = (Int(CGFloat(height - 1) * y) * width + Int(CGFloat(width - 1) * x)) * 4
        return (pixels[i], pixels[i + 1], pixels[i + 2])
    }
}
