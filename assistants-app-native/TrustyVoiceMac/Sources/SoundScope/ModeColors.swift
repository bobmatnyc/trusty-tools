import SwiftUI

/// Why: macOS writes a selected row in white on the accent colour, which is below 4.5:1 with the usual blue, and dims an inactive window.
/// What: colours of its own for the list of the modes, each as red, green and blue in 0...1. The list is solid, so Reduce
/// Transparency has nothing to change. The chosen row is blue, and grey while the window is not active.
/// Test: `everyLabelHasEnoughContrast`
package struct ModeColors: Equatable, Sendable {
    package let ground, text, quiet, live: SIMD3<Double>
    package let chosen, chosenText, inactive, inactiveText: SIMD3<Double>

    package static func of(_ scheme: ColorScheme, hasMoreContrast: Bool) -> ModeColors {
        switch (scheme == .dark, hasMoreContrast) {
        case (false, false): light
        case (true, false): dark
        case (false, true): strongLight
        case (true, true): strongDark
        }
    }

    private static let light = ModeColors(ground: rgb(0xEDEDF0), text: rgb(0x1A1A1A), quiet: rgb(0x55555A), live: rgb(0xB3261E),
                                          chosen: rgb(0x0A5FD0), chosenText: rgb(0xFFFFFF), inactive: rgb(0xC9C9CE), inactiveText: rgb(0x1A1A1A))
    private static let dark = ModeColors(ground: rgb(0x242426), text: rgb(0xF2F2F2), quiet: rgb(0xB8B8BE), live: rgb(0xFF8A80),
                                         chosen: rgb(0x0A5FD0), chosenText: rgb(0xFFFFFF), inactive: rgb(0x4A4A4E), inactiveText: rgb(0xF2F2F2))
    private static let strongLight = ModeColors(ground: rgb(0xFFFFFF), text: rgb(0x000000), quiet: rgb(0x2C2C2E), live: rgb(0x8C1610),
                                                chosen: rgb(0x00408F), chosenText: rgb(0xFFFFFF), inactive: rgb(0x3A3A3C), inactiveText: rgb(0xFFFFFF))
    private static let strongDark = ModeColors(ground: rgb(0x000000), text: rgb(0xFFFFFF), quiet: rgb(0xE5E5EA), live: rgb(0xFFB0A8),
                                               chosen: rgb(0x8EC5FF), chosenText: rgb(0x000000), inactive: rgb(0xD0D0D4), inactiveText: rgb(0x000000))

    private static func rgb(_ hex: UInt32) -> SIMD3<Double> {
        SIMD3(Double(hex >> 16 & 0xFF), Double(hex >> 8 & 0xFF), Double(hex & 0xFF)) / 255
    }
}

extension Color {
    package init(_ part: SIMD3<Double>) { self.init(.sRGB, red: part.x, green: part.y, blue: part.z) }
}
