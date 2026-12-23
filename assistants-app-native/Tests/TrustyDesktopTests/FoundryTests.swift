import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

@MainActor
final class FoundryTests: XCTestCase {
    func testChatColorsMatchWebTokensInBothAppearances() throws {
        let tokens: [(Color, Int, Int)] = [
            (Foundry.canvas, 0xf5efe7, 0x201612), (Foundry.raised, 0xefe6d8, 0x382513),
            (Foundry.accent, 0xb7410e, 0xd97742), (Foundry.text, 0x2b1c12, 0xf0e7d8),
            (Foundry.secondary, 0x6e5843, 0xcbb69c), (Foundry.border, 0xd8c9b4, 0x46311f),
            (Foundry.sidebar, 0x2b1c12, 0x171009)
        ]
        for appearance in [NSAppearance.Name.aqua, .darkAqua] {
            let nativeAppearance = try XCTUnwrap(NSAppearance(named: appearance))
            nativeAppearance.performAsCurrentDrawingAppearance {
                for (color, light, dark) in tokens {
                    guard let rgb = NSColor(color).usingColorSpace(.sRGB) else { return XCTFail("Missing RGB color") }
                    let actual = Int(round(rgb.redComponent * 255)) << 16
                        | Int(round(rgb.greenComponent * 255)) << 8 | Int(round(rgb.blueComponent * 255))
                    XCTAssertEqual(actual, appearance == .darkAqua ? dark : light)
                }
            }
        }
    }
}
