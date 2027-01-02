import Foundation

/// Why: the user must know why an answer was not spoken. No case holds a word of an answer, an address or a text of the Mac.
/// What: why Marin made no sound for an answer.
/// Test: `eachFailureWithoutSoundIsSilentAndSaysWhy`
enum MarinProblem: LocalizedError, Equatable {
    case tooLong, busy, late, sessionEnded, notConnected, unreachable, refused, broken, turnedOff, badSettings

    var errorDescription: String? {
        switch self {
        case .tooLong: "This answer is too long for Marin."
        case .busy: "Your Mac is busy with other spoken answers."
        case .late: "Marin made no sound in time."
        case .sessionEnded: "The session with your Mac has ended. Retry unlocks it and starts the conversation again."
        case .notConnected: "The app is not connected to your Mac."
        case .unreachable: "Your Mac cannot be reached."
        case .refused: "Your Mac could not get the Marin voice."
        case .broken: "The sound from your Mac was not usable."
        case .turnedOff: "The Marin voice was turned off."
        case .badSettings: "Your Mac did not accept the voice settings. Reset them under Your Mac."
        }
    }

    init(_ error: any Error) {
        self = switch error {
        case let problem as MarinProblem: problem
        // `ChatError`: the key of the session cannot sign.
        case is LinkError, is ChatError: .notConnected
        // Refused before the signature: the sign-in is over.
        case is SignInExpiry: .sessionEnded
        case is URLError: .unreachable
        case let refusal as SpeechRefusal: refusal.status == 429 ? .busy : .refused
        default: .broken
        }
    }
}

/// Why: #14837: the gateway says in the body of a 429 or 503 why Marin does not speak, such as the daily limit.
/// What: such an answer with a `code`. Without a code it is a `MarinProblem`, and a 429 then means busy.
/// Test: `aRefusalSaysWhy`, `theDailyLimitIsNamedWithItsAmounts` of Trusty Voice for the Mac
struct SpeechRefusal: Error {
    let status: Int
    let body: Data

    init?(status: Int, body: Data) {
        struct Code: Decodable { let code: String }
        guard (try? JSONDecoder().decode(Code.self, from: body)) != nil else { return nil }
        self.status = status
        self.body = body
    }
}

/// Why: only the Mac has the key for the voice, so the phone asks it for the sound.
/// What: the requests of the gateway for a spoken answer, signed as every other request (`ChatAPI.swift` of
/// Trusty Assistants has the same shapes). The body is the text of the answer, the voice settings only when the user changed
/// them, and the id of the conversation if there is one (#14837). It writes no log.
/// Test: `MarinClientTests`, `MarinControlsTests`
struct MarinClient: Sendable {
    typealias Receive = @Sendable ([Float]) -> Void
    typealias Allowed = @Sendable () async -> Bool

    /// UTF-8 bytes of an answer, about ten minutes of speech at 15 letters a second. Marin costs money for each minute, and
    /// the package holds the whole sound of a part in memory: about 58 MB for ten minutes. In JSON a byte becomes at
    /// most six, so the body stays under the 64 KiB of the gateway (`speech_limit` in `mobile_gateway.py`).
    static let textLimit = 9_000
    /// Bytes of a line of the answer. The gateway sends about 11 KB in one.
    static let lineLimit = 64 * 1024
    /// Bytes that are read of a refusal.
    static let refusalLimit = 4 * 1024
    let session: NativeSession

    static func body(for text: String, controls: MarinControls = .today, conversation: String? = nil) throws -> Data {
        guard text.utf8.count <= textLimit else { throw MarinProblem.tooLong }
        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        struct Body: Encodable { let text: String; let controls: MarinControls?; let conversation: String? }
        return try encoder.encode(Body(text: text, controls: controls == .today ? nil : controls, conversation: conversation))
    }

    /// Which settings the voice service knows. It waits less long than the first sound of an answer may take.
    func offer() async -> VoiceOffer {
        let request = URLRequest(url: session.base.appending(path: "speech/controls"),
                                 cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 3)
        guard let signed = try? session.signed(request), let (data, response) = try? await session.transport.data(for: signed),
              let http = response as? HTTPURLResponse else { return .silent }
        switch http.statusCode {
        case 200: return (try? JSONDecoder().decode(MarinOffer.self, from: data)).map(VoiceOffer.known) ?? .silent
        case 404: return .tooOld
        default: return .silent
        }
    }

    /// The Mac opens a connection for the next answer and keeps it for 30 s. Another device may take it, and
    /// `speak` works without it, so a failure means nothing.
    func warm() async {
        var request = URLRequest(url: session.base.appending(path: "speech/prepare"), timeoutInterval: 3)
        request.httpMethod = "POST"
        guard let signed = try? session.signed(request) else { return }
        _ = try? await session.transport.data(for: signed)
    }

    /// `receive` gets the sound in order. Returns only after the Mac said that all of it was sent: a gap, or an end
    /// without a word, throws. The request is closed when this returns, also after a cancel.
    /// `controls` must be `limited` to what this Mac named.
    func speak(_ text: String, controls: MarinControls = .today, conversation: String? = nil, receive: Receive) async throws {
        var request = URLRequest(url: session.base.appending(path: "speech"),
                                 cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 65)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try Self.body(for: text, controls: controls, conversation: conversation)
        let (bytes, response) = try await session.transport.bytes(for: session.signed(request))
        defer { bytes.task.cancel() }
        guard let http = response as? HTTPURLResponse else { throw MarinProblem.broken }
        switch http.statusCode {
        case 200: guard http.mimeType == "application/x-ndjson" else { throw MarinProblem.broken }
        case 400 where controls != .today: throw MarinProblem.badSettings
        case 401: throw MarinProblem.sessionEnded
        case 413: throw MarinProblem.tooLong
        case 429, 503:
            var body = Data()
            for try await byte in bytes.prefix(Self.refusalLimit) { body.append(byte) }
            if let refusal = SpeechRefusal(status: http.statusCode, body: body) { throw refusal }
            throw http.statusCode == 429 ? MarinProblem.busy : .refused
        default: throw MarinProblem.refused
        }
        struct Frame: Decodable { let audio: Data?; let done: Bool?; let error: String?; let skipped: Int? }
        try await withTaskCancellationHandler {
            var samples = PCMSamples(), hasGap = false, line: [UInt8] = []
            for try await byte in bytes {
                guard byte == UInt8(ascii: "\n") else {
                    guard line.count < Self.lineLimit else { throw MarinProblem.broken }
                    line.append(byte)
                    continue
                }
                guard !line.isEmpty else { continue }
                try Task.checkCancellation()
                let frame = try JSONDecoder().decode(Frame.self, from: Data(line))
                line.removeAll(keepingCapacity: true)
                if frame.error != nil { throw MarinProblem.refused }
                // The passages after it still come.
                if frame.skipped != nil { hasGap = true }
                if let audio = frame.audio {
                    let new = samples.take(audio)
                    if !new.isEmpty { receive(new) }
                }
                if frame.done == true {
                    guard !hasGap, samples.isWhole else { throw MarinProblem.broken }
                    return
                }
            }
            throw MarinProblem.broken
        } onCancel: {
            bytes.task.cancel()
        }
    }
}

/// Mono sound with 16 bits, the low byte first. A sample can be cut between two pieces.
struct PCMSamples {
    private var half: UInt8?
    var isWhole: Bool { half == nil }

    mutating func take(_ data: Data) -> [Float] {
        var samples: [Float] = []
        samples.reserveCapacity(data.count / 2 + 1)
        for byte in data {
            guard let low = half else { half = byte; continue }
            half = nil
            samples.append(Float(Int16(bitPattern: UInt16(byte) << 8 | UInt16(low))) / 32_768)
        }
        return samples
    }
}

// The settings stand here and not in a file of their own, because Trusty Voice for the Mac compiles this file too.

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
