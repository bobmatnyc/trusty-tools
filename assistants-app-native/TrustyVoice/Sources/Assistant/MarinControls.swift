import Foundation

/// Why: the user may try another way in which Marin reads, and with nothing changed all must be as before.
/// What: the three settings. `pace` and `pauseMs` are set exactly by the Mac's voice service; `tone` is only asked of
/// Marin. In JSON it has only what differs from `today`, in the names of the service.
/// Test: `MarinControlsTests`
struct MarinControls: Equatable, Sendable, Encodable {
    /// The words for a tone are in the service, so the app sends only its name.
    enum Tone: String, CaseIterable, Sendable {
        case today, warm, calm, cheerful, serious
        var title: String { self == .today ? "As today" : rawValue.capitalized }
    }

    static let paces = 80...120, paceStep = 5
    static let pauses = 0...1_000, pauseStep = 250
    static let today = MarinControls()

    /// Percent of the normal playback.
    var pace = 100
    /// Silence that is added between sentences.
    var pauseMs = 0
    var tone = Tone.today

    private enum CodingKeys: String, CodingKey { case pace, pauseMs = "pause_ms", tone }

    func encode(to encoder: any Encoder) throws {
        var fields = encoder.container(keyedBy: CodingKeys.self)
        if pace != Self.today.pace { try fields.encode(Double(pace) / 100, forKey: .pace) }
        if pauseMs != Self.today.pauseMs { try fields.encode(pauseMs, forKey: .pauseMs) }
        if tone != Self.today.tone { try fields.encode(tone.rawValue, forKey: .tone) }
    }

    /// What may be sent: a setting that the Mac did not name is as today.
    func limited(to offer: MarinOffer) -> MarinControls {
        var sent = Self.today
        if offer.pace?.contains(pace) == true { sent.pace = pace }
        if offer.pauseMs?.contains(pauseMs) == true { sent.pauseMs = pauseMs }
        if offer.tones.contains(tone) { sent.tone = tone }
        return sent
    }

    // MARK: The app's settings

    private static let paceKey = "marinPace", pauseKey = "marinPauseMs", toneKey = "marinTone"

    /// A value that this version does not know is as today.
    static func saved(in defaults: UserDefaults) -> MarinControls {
        var saved = today
        if let pace = defaults.object(forKey: paceKey) as? Int, paces.contains(pace) { saved.pace = pace }
        if let pause = defaults.object(forKey: pauseKey) as? Int, pauses.contains(pause) { saved.pauseMs = pause }
        if let tone = defaults.string(forKey: toneKey).flatMap(Tone.init(rawValue:)) { saved.tone = tone }
        return saved
    }

    func save(in defaults: UserDefaults) {
        defaults.set(pace, forKey: Self.paceKey)
        defaults.set(pauseMs, forKey: Self.pauseKey)
        defaults.set(tone.rawValue, forKey: Self.toneKey)
    }
}

/// Why: a voice service without a setting would ignore it and say nothing.
/// What: the settings that the Mac names, cut to what this app knows. Nil or an empty list: not named.
/// Test: `theAppReadsWhatTheMacNames`, `anAnswerThatIsNotUsableIsNoYes`
struct MarinOffer: Decodable, Equatable, Sendable {
    /// Percent.
    var pace: ClosedRange<Int>?
    var pauseMs: ClosedRange<Int>?
    var tones: Set<MarinControls.Tone> = []

    private enum CodingKeys: String, CodingKey { case pace, pauseMs = "pause_ms", tone }

    init(from decoder: any Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        func range<Value: Decodable>(_ key: CodingKeys, within known: ClosedRange<Int>,
                                     as number: (Value) -> Double) throws -> ClosedRange<Int>? {
            guard let ends = try fields.decodeIfPresent([Value].self, forKey: key)?.map(number) else { return nil }
            guard ends.count == 2, ends[0] <= ends[1] else {
                throw DecodingError.dataCorruptedError(forKey: key, in: fields, debugDescription: "no range")
            }
            // Clamped first, because a huge number does not fit into `Int`.
            let limits = ends.map { min(max($0, -1_000_000), 1_000_000) }
            let low = max(Int(limits[0].rounded(.up)), known.lowerBound), high = min(Int(limits[1].rounded(.down)), known.upperBound)
            return low < high ? low...high : nil
        }
        // In thousandths first: 1.15 is stored a little lower.
        pace = try range(.pace, within: MarinControls.paces) { (value: Double) in (value * 1_000).rounded() / 10 }
        pauseMs = try range(.pauseMs, within: MarinControls.pauses) { (value: Int) in Double(value) }
        tones = Set(try fields.decodeIfPresent([String].self, forKey: .tone)?.compactMap(MarinControls.Tone.init(rawValue:)) ?? [])
    }
}

/// What the app knows about the Mac's voice service in this session.
enum VoiceOffer: Equatable, Sendable {
    /// It was not asked, or the answer is still to come.
    case unknown
    /// It has no such question, so it has no settings.
    case tooOld
    /// No usable answer. The page "Your Mac" asks once more.
    case silent
    case known(MarinOffer)
}
