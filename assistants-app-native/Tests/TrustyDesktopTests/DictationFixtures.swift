import AVFoundation
import AppKit
import SwiftUI
import XCTest
@testable import TrustyDesktop

/// A speech model without files or a network. `answer` nil holds each recording until `finish`.
@MainActor @Observable final class FakeSpeechModel: SpeechModel {
    let name = "Sample model"
    let about = "Sample language."
    let downloadBytes: Int64 = 460_000_000
    var state = SpeechModelState.ready
    @ObservationIgnored var answer: Result<String, ChatError>? = .success("spoken words")
    @ObservationIgnored private(set) var heard: [[Float]] = []
    @ObservationIgnored private(set) var calls: [String] = []
    @ObservationIgnored private var held: [CheckedContinuation<String, any Error>] = []

    func download() { calls.append("download") }
    func cancelDownload() { calls.append("cancel") }
    func prepare() { calls.append("prepare"); state = .preparing }
    func release() { calls.append("release"); state = .released }

    func transcribe(_ samples: [Float]) async throws -> String {
        heard.append(samples)
        if let answer { return try answer.get() }
        return try await withCheckedThrowingContinuation { held.append($0) }
    }

    /// Answers the oldest held recording.
    func finish(_ words: String) { held.removeFirst().resume(returning: words) }
    func fail() { held.removeFirst().resume(throwing: ChatError("Made-up failure.")) }
    func finishAll() {
        for one in held { one.resume(throwing: CancellationError()) }
        held = []
    }
}

/// The real dictation, fed with samples in place of a microphone and without permission prompts.
@MainActor final class FedDictation: DesktopDictation {
    var format = SampleCollector.format
    var brokenMicrophone = false
    private var feed: AVAudioNodeTapBlock?

    override func toggle(keep: @escaping (String) -> Void) {
        if active, !recognizing { return finishManualInput() }
        beginMessage(keep: keep)
        if brokenMicrophone { return fail("No microphone.") }
        guard speechEngine.usesModel else { return }
        do { try openInput() } catch { XCTFail("\(error)") }
    }

    /// As each capture route does.
    func openInput() throws {
        feed = try recognitionInput(recognizer: nil, format: format, localOnly: false, processedInput: false) { _, _, _, _ in }
    }

    /// Puts `samples` on the last channel; the others are silent.
    func hear(_ samples: [Float]) throws {
        try XCTUnwrap(feed)(try pcm(samples, format), AVAudioTime(hostTime: mach_absolute_time()))
    }

    func hearVoice() throws { try hear(tone(seconds: 0.05, rate: format.sampleRate)) }
}

@MainActor func pcm(_ samples: [Float], _ format: AVAudioFormat) throws -> AVAudioPCMBuffer {
    let buffer = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(samples.count)))
    buffer.frameLength = AVAudioFrameCount(samples.count)
    let channels = try XCTUnwrap(buffer.floatChannelData)
    for channel in 0..<Int(format.channelCount) { channels[channel].update(repeating: 0, count: samples.count) }
    channels[Int(format.channelCount) - 1].update(from: samples, count: samples.count)
    return buffer
}

/// A 440 Hz tone, well above the level that counts as a voice.
func tone(seconds: Double, rate: Double) -> [Float] {
    (0..<Int(seconds * rate)).map { Float(0.5 * sin(2 * .pi * 440 * Double($0) / rate)) }
}

/// #14811: the `input` mark that a turn request carries. A URL protocol sees the body as a stream.
func turnMark(_ request: URLRequest) -> String? {
    var body = request.httpBody ?? Data()
    if let stream = request.httpBodyStream {
        stream.open()
        defer { stream.close() }
        var buffer = [UInt8](repeating: 0, count: 4096)
        while true {
            let count = stream.read(&buffer, maxLength: buffer.count)
            if count <= 0 { break }
            body.append(contentsOf: buffer.prefix(count))
        }
    }
    return (try? JSONSerialization.jsonObject(with: body) as? [String: Any])?["input"] as? String
}

/// Accepts every turn and every file, and counts the turns.
final class CountingTransport: URLProtocol, @unchecked Sendable {
    nonisolated(unsafe) static var turns = 0
    /// #14811: the mark of each turn, in send order.
    nonisolated(unsafe) static var marks: [String?] = []
    /// Requests with this in their path get no answer until it changes.
    nonisolated(unsafe) static var held: String?
    nonisolated(unsafe) static var refusesTurns = false
    /// The size that the receipt of a file names.
    static let fileBytes = 4

    static func reset() {
        turns = 0
        marks = []
        held = nil
        refusesTurns = false
    }

    private static func holds(_ path: String) -> Bool { held.map(path.contains) ?? false }
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let path = request.url!.path
        var type = "application/json", text = "{}", code = 404
        if path.hasSuffix("/chat/turn") {
            Self.turns += 1
            Self.marks.append(turnMark(request))
            code = Self.refusesTurns ? 503 : 200
            text = Self.refusesTurns ? #"{"error":"unavailable"}"#
                : #"{"turn_id":"v","thread":{"id":"one","assistant":"sample","name":"Test","project":"Inbox"}}"#
        } else if path.contains("/chat/attach/") {
            code = 200
            text = #"{"id":"f","name":"notes.txt","size":\#(Self.fileBytes)}"#
        } else if path.hasSuffix("/stream/v") {
            code = 200
            type = "text/event-stream"
            text = "event: chunk\ndata: {\"text\":\"Hello\"}\n\nevent: done\ndata: {}\n\n"
        }
        while Self.holds(path) { usleep(5000) }
        let response = HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: "HTTP/1.1",
                                       headerFields: ["Content-Type": type])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

/// The composer of the selected conversation while the gate is open, wired as `SessionView` and `DesktopView` do.
struct DictationThreads: View {
    let gate: SessionGate
    let fresh: @MainActor () -> DesktopDictation
    var body: some View {
        if let store = gate.store, let key = store.selection {
            DesktopComposer(draft: Binding(get: { store.drafts[key, default: ""] }, set: { store.drafts[key] = $0 }),
                            pointSize: 16,
                            action: ComposerAction(phase: store.phase[key], stopping: false, canSend: !store.drafts[key, default: ""].isEmpty),
                            accent: .orange, send: { Task { await store.send(key) } }, stop: {},
                            sendVoice: { XCTFail("sent as voice: " + $0) },
                            dictationShown: { gate.dictations.keep($0, for: key, shown: $1) },
                            noteDictated: { store.draftBox.noteDictated(key) }, // #14811
                            dictation: gate.dictations[key] ?? fresh()).id(key).frame(width: 700)
        }
    }
}
