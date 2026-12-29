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
        default: .broken
        }
    }
}

/// Why: only the Mac has the key for the voice, so the phone asks it for the sound.
/// What: the requests of the gateway for a spoken answer, signed as every other request (`ChatAPI.swift` of
/// Trusty Assistants has the same shapes). The body is the text of the answer and, only when the user changed them, the
/// voice settings. It writes no log.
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
    let session: NativeSession

    static func body(for text: String, controls: MarinControls = .today) throws -> Data {
        guard text.utf8.count <= textLimit else { throw MarinProblem.tooLong }
        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        guard controls != .today else { return try encoder.encode(["text": text]) }
        struct Body: Encodable { let text: String; let controls: MarinControls }
        return try encoder.encode(Body(text: text, controls: controls))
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
    func speak(_ text: String, controls: MarinControls = .today, receive: Receive) async throws {
        var request = URLRequest(url: session.base.appending(path: "speech"),
                                 cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 65)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try Self.body(for: text, controls: controls)
        let (bytes, response) = try await session.transport.bytes(for: session.signed(request))
        defer { bytes.task.cancel() }
        guard let http = response as? HTTPURLResponse else { throw MarinProblem.broken }
        switch http.statusCode {
        case 200: guard http.mimeType == "application/x-ndjson" else { throw MarinProblem.broken }
        case 400 where controls != .today: throw MarinProblem.badSettings
        case 401: throw MarinProblem.sessionEnded
        case 413: throw MarinProblem.tooLong
        case 429: throw MarinProblem.busy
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
