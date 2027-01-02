/// Samples per second and channels of one side of the voice unit.
struct SoundFormat: Equatable, Sendable, CustomStringConvertible {
    var rate: Double
    var channels: UInt32
    var description: String { "\(Int(rate)) Hz \(channels) ch" }
}

/// Why: on a Mac the voice unit has one app-side format for the microphone and one for the speaker. Apple, `AVAudioIONode
/// setVoiceProcessingEnabled(_:)`: "The output format of the input node and the input format of the output node have to be
/// the same and they can only be changed when the engine is in a stopped state." Left alone, `AVAudioEngine` sets the
/// speaker side to the speaker's own format, and nobody sets the microphone side. Then the unit fails with -10875.
/// What: the format for both sides, from what the unit says after voice processing is on. The unit itself converts to the
/// devices, so these may have other rates and channel counts.
/// Test: `VoiceFormatsTests`; the unit itself by `echoRemovalStartsOnThisMac`
enum VoiceSetup: Equatable, Sendable {
    /// The format that the unit chose for the microphone, on both sides.
    case unitFormat
    /// The second try: one channel at the microphone's own rate, set on both sides.
    case oneChannel

    struct Formats: Equatable, Sendable {
        /// From the mixer to the output node.
        let speaker: SoundFormat
        /// For the microphone's tap, which sets that side. Nil leaves the side as it is: a tap at another rate than the
        /// microphone's raises an uncatchable exception.
        let microphone: SoundFormat?
    }

    /// `hardware` is the input format of the input node, `unit` its output format.
    func formats(hardware: SoundFormat, unit: SoundFormat) -> Formats {
        let isHardwareRate = unit.rate == hardware.rate
        switch self {
        case .unitFormat:
            // The unit can add channels of its own on the microphone side; the first one is the voice.
            let both = SoundFormat(rate: unit.rate, channels: unit.channels <= 2 ? unit.channels : 1)
            return Formats(speaker: both, microphone: isHardwareRate ? both : nil)
        case .oneChannel:
            let both = SoundFormat(rate: hardware.rate, channels: 1)
            return Formats(speaker: both, microphone: both)
        }
    }
}
