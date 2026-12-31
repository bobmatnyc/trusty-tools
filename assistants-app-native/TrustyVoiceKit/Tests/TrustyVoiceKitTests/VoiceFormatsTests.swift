import Testing
@testable import TrustyVoiceKit

struct VoiceFormatsTests {
    struct Case: Sendable {
        let hardware, unit: SoundFormat
        let first, second: VoiceSetup.Formats
    }

    private static func sound(_ rate: Double, _ channels: UInt32) -> SoundFormat { SoundFormat(rate: rate, channels: channels) }

    static let cases = [
        // #14807: a Yeti and a Pebble V3, both 48000 Hz and 2 channels. The unit began at 44100 Hz.
        Case(hardware: sound(48_000, 2), unit: sound(44_100, 2),
             first: .init(speaker: sound(44_100, 2), microphone: nil),
             second: .init(speaker: sound(48_000, 1), microphone: sound(48_000, 1))),
        // The same devices, when the unit takes the microphone's rate.
        Case(hardware: sound(48_000, 2), unit: sound(48_000, 2),
             first: .init(speaker: sound(48_000, 2), microphone: sound(48_000, 2)),
             second: .init(speaker: sound(48_000, 1), microphone: sound(48_000, 1))),
        // Three microphones, with channels that the unit adds.
        Case(hardware: sound(48_000, 3), unit: sound(48_000, 9),
             first: .init(speaker: sound(48_000, 1), microphone: sound(48_000, 1)),
             second: .init(speaker: sound(48_000, 1), microphone: sound(48_000, 1))),
        // A Bluetooth headset.
        Case(hardware: sound(16_000, 1), unit: sound(24_000, 1),
             first: .init(speaker: sound(24_000, 1), microphone: nil),
             second: .init(speaker: sound(16_000, 1), microphone: sound(16_000, 1)))
    ]

    @Test(arguments: VoiceFormatsTests.cases) func bothSidesOfTheVoiceUnitHaveOneFormat(example: Case) {
        let first = VoiceSetup.unitFormat.formats(hardware: example.hardware, unit: example.unit)
        let second = VoiceSetup.oneChannel.formats(hardware: example.hardware, unit: example.unit)
        #expect(first == example.first && second == example.second)
        for formats in [first, second] {
            #expect(formats.speaker == formats.microphone ?? example.unit, "Apple's condition")
            #expect(formats.microphone.map { $0.rate == example.hardware.rate } ?? true, "another rate ends the app")
        }
    }
}
