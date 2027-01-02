import Foundation
import SwiftUI

/// One colour as numbers, so that a test can measure its contrast.
struct Ink: Equatable, Sendable {
    let red: Double, green: Double, blue: Double

    init(_ hex: UInt32) {
        red = Double(hex >> 16 & 0xFF) / 255
        green = Double(hex >> 8 & 0xFF) / 255
        blue = Double(hex & 0xFF) / 255
    }

    var color: Color { Color(.sRGB, red: red, green: green, blue: blue) }

    /// The contrast of WCAG 2, 1 to 21.
    func contrast(with other: Ink) -> Double {
        let lights = [luminance, other.luminance]
        return (max(lights[0], lights[1]) + 0.05) / (min(lights[0], lights[1]) + 0.05)
    }

    private var luminance: Double {
        func linear(_ value: Double) -> Double { value <= 0.04045 ? value / 12.92 : pow((value + 0.055) / 1.055, 2.4) }
        return 0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue)
    }
}

/// Why: the system's secondary and orange texts are below 4.5:1 on white.
/// What: the colours of the conversation in light and dark, on the plain ground of the Beta section.
/// Test: `everyTextAndButtonHasEnoughContrast`
struct ConversationColors: Equatable, Sendable {
    let ground: Ink, text: Ink, quiet: Ink, warning: Ink, live: Ink
    /// Behind the white words of a button.
    let start = Ink(0x0A5FD0), stop = Ink(0xC01F1F), off = Ink(0x5C5C60)
    let onButton = Ink(0xFFFFFF)

    static let light = ConversationColors(ground: Ink(0xFFFFFF), text: Ink(0x1A1A1A), quiet: Ink(0x55555A), warning: Ink(0x8A4B00),
                                          live: Ink(0xB3261E))
    static let dark = ConversationColors(ground: Ink(0x1E1E1E), text: Ink(0xF2F2F2), quiet: Ink(0xB8B8BE), warning: Ink(0xFFB454),
                                         live: Ink(0xFF8A80))

    static func of(_ scheme: ColorScheme) -> ConversationColors { scheme == .dark ? dark : light }
}
