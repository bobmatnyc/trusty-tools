/// Why: a rule and a log need to know how loud a sound was and how sure the engine was of its words.
/// What: the numbers of one whole recording. Nil means that nobody knows the number; it never becomes 0. When the engine
/// gives a number for each window of the sound, this is the one that speaks most against the text.
/// Test: `RecognitionNumbersTests`
public struct RecognitionNumbers: Equatable, Sendable {
    /// The loudest tenth of a second, as the root of the mean square, 0...1.
    public let loudest: Float?
    /// The level of the background, in the same unit.
    public let background: Float?
    /// The probability that nobody speaks, 0...1. The highest one.
    public let noSpeech: Float?
    /// The mean log probability of the tokens, 0 or less. The lowest one.
    public let meanLogProbability: Float?
    /// How well the text can be compressed; repeated text has a high one. The highest one.
    public let compression: Float?
    /// Above 0 when an earlier attempt failed. The highest one.
    public let temperature: Float?
    /// How far the words are above the background: the third loudest tenth in the place of a part, divided by the background.
    /// 0 when the place is shorter. The lowest one of all parts.
    public let rise: Float?
    /// Nil when the recording is not quiet, or has no words.
    public var quietVerdict: QuietVerdict?

    public init(loudest: Float? = nil, background: Float? = nil, noSpeech: Float? = nil, meanLogProbability: Float? = nil,
                compression: Float? = nil, temperature: Float? = nil, rise: Float? = nil) {
        self.loudest = loudest
        self.background = background
        self.noSpeech = noSpeech
        self.meanLogProbability = meanLogProbability
        self.compression = compression
        self.temperature = temperature
        self.rise = rise
    }
}

/// What the rule for quiet speech in Trusty Voice for the Mac says about a text. All but `insert` hold it. Names only, for a log.
public enum QuietVerdict: Equatable, Sendable {
    case insert
    /// Not clearly louder than the background.
    case nearBackground
    /// The engine was not sure, or not at its first attempt.
    case unsure
    /// A number is missing or impossible.
    case numberMissing
    /// The text has a doubt that is not about the quiet recording.
    case otherDoubt
}
