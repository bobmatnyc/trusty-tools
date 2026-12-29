// Derived from Muesli for iOS, https://github.com/Muesli-HQ/muesli-ios
// base 38739a0b0f5b5e5948e3a42165dad27b900fb09a, Muesli/StreamingMeetingRecorder.swift.
// Copyright (c) 2026 Pranav Hari. MIT License; full text in LICENSE-muesli-ios.
// Modifications Copyright (c) 2026 Bob Matsuoka.

import AVFAudio

/// Why: speech engines take 16 kHz mono, and a sample-rate converter holds back its last few
/// milliseconds until it is told that the input ended. Upstream never told it.
/// What: converts any input format to 16 kHz mono Float32, or to another rate for playback.
/// `flush` returns the held samples and ends the current input; the next buffer starts a new one.
/// Test: `flushReturnsTheHeldTail`, `formatChangeKeepsTheOldTail`
struct SpeechResampler {
    static let format = AVAudioFormat(standardFormatWithSampleRate: 16_000, channels: 1)!
    private var converter: AVAudioConverter?
    private let output: AVAudioFormat

    /// `output` must be mono Float32.
    init(to output: AVAudioFormat = Self.format) { self.output = output }

    enum Failure: Error { case unsupportedFormat, noOutputBuffer, conversion }

    /// Hands one buffer to the converter's callback, which runs synchronously inside `convert`.
    private final class Input: @unchecked Sendable {
        var buffer: AVAudioPCMBuffer?
        let whenEmpty: AVAudioConverterInputStatus
        init(_ buffer: AVAudioPCMBuffer?, whenEmpty: AVAudioConverterInputStatus) {
            self.buffer = buffer
            self.whenEmpty = whenEmpty
        }
    }

    mutating func convert(_ buffer: AVAudioPCMBuffer) throws -> [Float] {
        var samples: [Float] = []
        if let converter, converter.inputFormat != buffer.format { samples = try flush() }
        if buffer.format == output { return samples + Self.samples(of: buffer) }
        if converter == nil { converter = AVAudioConverter(from: buffer.format, to: output) }
        guard let converter else { throw Failure.unsupportedFormat }
        return try samples + Self.run(converter, Input(buffer, whenEmpty: .noDataNow))
    }

    mutating func flush() throws -> [Float] {
        guard let converter else { return [] }
        self.converter = nil
        return try Self.run(converter, Input(nil, whenEmpty: .endOfStream))
    }

    private static func run(_ converter: AVAudioConverter, _ input: Input) throws -> [Float] {
        var samples: [Float] = []
        while true {
            guard let output = AVAudioPCMBuffer(pcmFormat: converter.outputFormat, frameCapacity: 4_096) else {
                throw Failure.noOutputBuffer
            }
            var error: NSError?
            let status = converter.convert(to: output, error: &error) { _, status in
                guard let buffer = input.buffer else {
                    status.pointee = input.whenEmpty
                    return nil
                }
                input.buffer = nil
                status.pointee = .haveData
                return buffer
            }
            if let error { throw error }
            guard status != .error else { throw Failure.conversion }
            samples += Self.samples(of: output)
            if status != .haveData || output.frameLength == 0 { return samples }
        }
    }

    private static func samples(of buffer: AVAudioPCMBuffer) -> [Float] {
        guard let data = buffer.floatChannelData?[0] else { return [] }
        return Array(UnsafeBufferPointer(start: data, count: Int(buffer.frameLength)))
    }
}
