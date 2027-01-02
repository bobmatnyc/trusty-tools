import LocalSpeech

/// What an engine says about one window of up to 30 seconds. A value that is not finite counts as missing.
public struct WindowNumbers: Equatable, Sendable {
    public let noSpeech: Float?
    public let meanLogProbability: Float?
    public let compression: Float?
    public let temperature: Float?

    public init(noSpeech: Float? = nil, meanLogProbability: Float? = nil, compression: Float? = nil, temperature: Float? = nil) {
        self.noSpeech = Self.known(noSpeech)
        self.meanLogProbability = Self.known(meanLogProbability)
        self.compression = Self.known(compression)
        self.temperature = Self.known(temperature)
    }

    private static func known(_ value: Float?) -> Float? { value.flatMap { $0.isFinite ? $0 : nil } }
}

extension RecognitionNumbers {
    /// Of all windows the worst value; missing when one window has none. Each part has the numbers of its window.
    init(_ sound: Loudness, _ parts: [SpokenPart]) {
        func worst(_ values: [Float?], _ pick: ([Float]) -> Float?) -> Float? {
            let known = values.compactMap { $0 }
            return known.count == values.count ? pick(known) : nil
        }
        let windows = parts.map(\.window)
        self.init(loudest: sound.background == nil ? nil : sound.loudest, background: sound.background,
                  noSpeech: worst(windows.map(\.noSpeech)) { $0.max() },
                  meanLogProbability: worst(windows.map(\.meanLogProbability)) { $0.min() },
                  compression: worst(windows.map(\.compression)) { $0.max() },
                  temperature: worst(windows.map(\.temperature)) { $0.max() },
                  rise: worst(parts.map(sound.rise(of:))) { $0.min() })
    }
}

/// Why: quiet real words should go in without a question, but Whisper also invents sentences in quiet noise.
/// What: a text of a quiet recording may go in when its words are clearly above the background, Whisper was sure at
/// its first attempt, and there is no other doubt. Everything unknown holds the text.
/// Test: `QuietSpeechTests`; the limits: `remote-model-test.sh measure`
enum QuietSpeech {
    /// THE SWITCH. On: a quiet text that the rule accepts goes in like a loud one, and every other quiet text is held.
    /// Off: each quiet text is held, and the rule only speaks to the log.
    static let isSwitchedOn = true

    /// Each limit itself is still accepted.
    enum Limit {
        /// L: the mean log probability is at least this.
        static let meanLogProbability: Float = -0.5
        /// N: the no-speech probability is at most this.
        static let noSpeech: Float = 0.3
        /// WhisperKit's own limit.
        static let compression: Float = 2.4
        /// So many times the background, 12 dB.
        static let rise: Float = 4
        /// So many tenths of a second in the place of each part.
        static let tenths = 3
        /// The background is never taken for quieter, about -66 dB.
        static let background: Float = 0.0005
    }

    /// Nil when the recording is not quiet: then this rule says nothing.
    static func verdict(on numbers: RecognitionNumbers, doubts: Set<Doubt>) -> QuietVerdict? {
        guard doubts.contains(.quietRecording) else { return nil }
        guard doubts == [.quietRecording] else { return .otherDoubt }
        guard let loudest = numbers.loudest, let background = numbers.background, let rise = numbers.rise,
              let noSpeech = numbers.noSpeech, let mean = numbers.meanLogProbability,
              let compression = numbers.compression, let temperature = numbers.temperature,
              [loudest, background, rise, noSpeech, mean, compression, temperature].allSatisfy(\.isFinite),
              loudest > 0, background > 0, rise >= 0, (0...1).contains(noSpeech), mean <= 0, compression > 0,
              temperature >= 0 else { return .numberMissing }
        guard rise >= Limit.rise else { return .nearBackground }
        guard temperature == 0, compression <= Limit.compression, mean >= Limit.meanLogProbability,
              noSpeech <= Limit.noSpeech else { return .unsure }
        return .insert
    }
}
