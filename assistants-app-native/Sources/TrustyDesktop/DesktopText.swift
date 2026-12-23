import AppKit
import CoreText
import SwiftUI

enum DesktopText {
    static let steps = -3...6
    private static let register: Void = {
        let resource = Bundle.main.url(forResource: "IBMPlexSans", withExtension: "ttf", subdirectory: "Fonts")
            ?? Bundle.module.url(forResource: "IBMPlexSans", withExtension: "ttf", subdirectory: "Fonts")
        if let resource { CTFontManagerRegisterFontsForURL(resource as CFURL, .process, nil) }
    }()

    static func native(size: CGFloat) -> NSFont {
        _ = register
        return NSFont(name: "IBMPlexSans-Regular", size: size) ?? .systemFont(ofSize: size)
    }

    static func pointSize(step: Int, base: CGFloat = 15.3) -> CGFloat {
        base * pow(1.12, Double(step))
    }

    static func font(step: Int, base: CGFloat = 17) -> Font {
        Font(native(size: pointSize(step: step, base: base)))
    }

    static func extraLeading(size: CGFloat, multiple: CGFloat) -> CGFloat {
        let font = native(size: size)
        return max(0, size * multiple - (font.ascender - font.descender + font.leading))
    }
}
