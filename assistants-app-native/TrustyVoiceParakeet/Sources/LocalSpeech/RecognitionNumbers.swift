/// Why: later a rule and a log need to know how loud a sound was and how sure the engine was of its words.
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

    public init(loudest: Float? = nil, background: Float? = nil, noSpeech: Float? = nil, meanLogProbability: Float? = nil,
                compression: Float? = nil, temperature: Float? = nil) {
        self.loudest = loudest
        self.background = background
        self.noSpeech = noSpeech
        self.meanLogProbability = meanLogProbability
        self.compression = compression
        self.temperature = temperature
    }
}
