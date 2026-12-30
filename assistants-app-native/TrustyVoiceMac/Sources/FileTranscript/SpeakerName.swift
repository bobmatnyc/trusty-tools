/// Why: a name is one short line of text that the user types; it must not break the window or the copied lines.
/// What: line breaks, tabs and other control characters become spaces. Invisible format characters go, because some
/// turn the direction of the text around them; only the two joiners stay, which Persian and emoji need. Right-to-left
/// letters are not touched. A name of only blank-looking characters is no name.
/// Test: `SpeakerNameTests`
enum SpeakerName {
    static let maximumCharacters = 40
    /// One character can carry any number of accents. This limit comes first, so a huge paste costs nothing.
    static let maximumScalars = 160

    static func cleaned(_ typed: String) -> String? {
        var scalars: [Unicode.Scalar] = []
        for scalar in typed.unicodeScalars {
            guard scalars.count < maximumScalars else { break }
            switch scalar.properties.generalCategory {
            case .control, .lineSeparator, .paragraphSeparator, .spaceSeparator:
                if let last = scalars.last, last != " " { scalars.append(" ") }
            case .format:
                if scalar == "\u{200C}" || scalar == "\u{200D}" { scalars.append(scalar) }
            default: scalars.append(scalar)
            }
        }
        var name = String(String(String.UnicodeScalarView(scalars)).prefix(maximumCharacters))
        while name.last == " " { name.removeLast() }
        return name.unicodeScalars.allSatisfy(looksBlank) ? nil : name
    }

    /// Unicode lists the Hangul fillers and the joiners as ignorable, but not the empty Braille cell.
    private static func looksBlank(_ scalar: Unicode.Scalar) -> Bool {
        scalar == " " || scalar == "\u{2800}" || scalar.properties.isDefaultIgnorableCodePoint
    }
}
