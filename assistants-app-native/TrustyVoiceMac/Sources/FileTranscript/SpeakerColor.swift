/// Why: the user sees at a glance who speaks, in light and in dark mode.
/// What: the colour follows from the speaker's number alone, so it is the same in the whole transcript. After twelve
/// speakers the colours repeat; the label beside them never does.
/// Test: `SpeakerColorTests`
struct SpeakerColor: Hashable {
    /// 0xRRGGBB for text on a light and on a dark background.
    let light: UInt32
    let dark: UInt32

    static let all = [
        SpeakerColor(light: 0x1164D7, dark: 0x76ABF4), // blue
        SpeakerColor(light: 0xB14709, dark: 0xF68D51), // orange
        SpeakerColor(light: 0x117834, dark: 0x1CC253), // green
        SpeakerColor(light: 0xA131C6, dark: 0xCF91E3), // purple
        SpeakerColor(light: 0xCF1736, dark: 0xF28A9B), // red
        SpeakerColor(light: 0x07747E, dark: 0x0BB9C9), // teal
        SpeakerColor(light: 0x7F6603, dark: 0xCCA405), // yellow
        SpeakerColor(light: 0xC01B89, dark: 0xED84CA), // pink
        SpeakerColor(light: 0x684FE0, dark: 0xAB9DEE), // violet
        SpeakerColor(light: 0x48730D, dark: 0x75BA15), // lime
        SpeakerColor(light: 0x885F41, dark: 0xC5A187), // brown
        SpeakerColor(light: 0x3F6E8C, dark: 0x8FB6CE)  // slate
    ]

    /// Nil for words without a speaker.
    static func of(_ speaker: Int?) -> SpeakerColor? {
        guard let speaker, speaker > 0 else { return nil }
        return all[(speaker - 1) % all.count]
    }
}
