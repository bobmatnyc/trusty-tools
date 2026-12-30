/// Why: the microphone opens as soon as a reply ends and may still hear its last sound in the room.
/// What: the first turn after a reply may be an echo when it has sound from the reply's last moments,
/// when it was never loud, or when words came before anything loud. Once `settled` has passed without
/// words or a loud sound the echo is over, so steady noise does not mark a later answer.
/// Test: `ReplyEchoTests`
struct ReplyEcho {
    static let tail = Duration.milliseconds(320)
    static let settled = Duration.seconds(1)

    let ended: Duration
    /// The start of the first faint and of the first loud sound.
    private(set) var sounded: Duration?
    private(set) var loud: Duration?
    private var firstText: Duration?
    private var isOver = false

    init(ended: Duration) { self.ended = ended }

    mutating func heard(rms: Float, from start: Duration) {
        if rms > 0.003, sounded == nil { sounded = start }
        if rms > 0.008, loud == nil { loud = start }
    }

    mutating func noteText(at now: Duration) { firstText = firstText ?? now }

    /// Returns true once, when the echo is over. Recognition should then start again without the reply's tail.
    mutating func settle(at now: Duration) -> Bool {
        guard !isOver, firstText == nil, loud == nil, now - ended >= Self.settled else { return false }
        isOver = true
        sounded = nil
        return true
    }

    /// `latency` is the time from the air to the app.
    func isPossible(latency: Duration) -> Bool {
        guard let sounded, let loud else { return true }
        return sounded - ended <= Self.tail + latency || firstText.map { $0 < loud } == true
    }

    /// True when the words occur in the reply, one after the other.
    static func matches(_ text: String, reply: String) -> Bool {
        let words = HeardText(text: text).words, spoken = HeardText(text: reply).words
        guard !words.isEmpty, words.count <= spoken.count else { return false }
        return (0...(spoken.count - words.count)).contains { spoken[$0..<($0 + words.count)].elementsEqual(words) }
    }
}

/// Why: a click or a short noise must not pause the reply.
/// What: true once `needed` of voiced audio came without a quiet chunk between.
/// Test: `onlySustainedVoicePausesTheReply`
struct VoicedGate {
    static let needed = Duration.milliseconds(120)
    static func isVoice(_ rms: Float) -> Bool { rms > 0.012 }
    private var voiced = Duration.zero

    mutating func passes(rms: Float, length: Duration) -> Bool {
        voiced = Self.isVoice(rms) ? voiced + length : .zero
        return voiced >= Self.needed
    }
}

/// Why: the first words of an interruption come while the reply still sounds, so what is heard then can be
/// the user, the reply, or both. It must reach the recognizer, and it must not pass for the user's words.
/// What: when the reply was paused, how long to wait for words, and whether the words are the user's. The
/// turn is marked as a possible echo unless a voice went on after the last sound of the reply could have
/// arrived, and the transcript gained words after that voice. Noise alone brings no words.
/// Limits: these count as gained words after that voice, so an echo can still pass without the mark:
/// - echo words that the recognizer reports only then;
/// - a new spelling with more words, such as "can not" for "cannot";
/// - a new spelling of a short phrase, not final and at least 0.7 s after the last result, because
///   `DictationTranscript` can append it.
///
/// The mark also stays on a clear short answer with no more words than an echo before it, such as "stop"
/// after "red car". Its text and loudness are the same as for an echo respelled as "bread" in noise. Only
/// the audio times of the words could tell, and partial results often carry none.
///
/// Test: `BargeInTests`
struct BargeIn {
    /// The reply goes on after this long without a voice, and after `limit` in any case.
    static let silence = Duration.milliseconds(700)
    static let limit = Duration.seconds(2)
    /// After words came, a voice that starts again after this gap proves nothing about them.
    private static let gap = Duration.milliseconds(400)

    private let paused: Duration
    private let cleanFrom: Duration
    private var lastVoice: Duration
    private var gate = VoicedGate()
    private var hasWords = false
    /// The most words heard since the pause, with those rejected as the reply's own.
    private var wordCount = 0
    private var isDecided = false
    /// 0.12 s of sound as loud as a voice came that cannot be the reply.
    private var hasCleanVoice = false
    /// True once words came after the clean voice.
    private(set) var isUser = false

    init(paused: Duration, latency: VoiceLatency) {
        self.paused = paused
        lastVoice = paused
        let tail = max(ReplyEcho.tail, latency.output + latency.buffer * 2 + .milliseconds(180))
        cleanFrom = paused + tail + latency.input
    }

    mutating func heard(rms: Float, length: Duration, at now: Duration) {
        if hasWords, now - lastVoice > Self.gap { isDecided = true }
        if VoicedGate.isVoice(rms) { lastVoice = now }
        guard !isDecided, now - length >= cleanFrom else { return }
        if gate.passes(rms: rms, length: length) {
            hasCleanVoice = true
            isDecided = true
        }
    }

    /// `count` is the number of words in the turn so far. A new spelling adds none.
    mutating func noteWords(_ count: Int) {
        hasWords = true
        if hasCleanVoice, count > wordCount { isUser = true }
        wordCount = max(wordCount, count)
    }

    /// Words that match the reply. A new spelling of them must not pass for new words later.
    mutating func noteRejected(_ count: Int) { wordCount = max(wordCount, count) }

    func isFalseAlarm(at now: Duration) -> Bool {
        now - lastVoice >= Self.silence || now - paused >= Self.limit
    }
}
