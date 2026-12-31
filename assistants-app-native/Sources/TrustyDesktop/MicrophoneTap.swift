import AVFoundation
import Accelerate
import os

/// Why: every capture route and both engines must hear the same single microphone channel.
/// What: the block of a capture. It picks the microphone channel, takes the playback echo out, writes the level
/// and the waveform, and hands the mono buffer to `sink`. It runs on a realtime audio queue.
/// Test: `testTheStrongestChannelReachesTheModelAsMono`, `LiveDialogueTests`.
enum MicrophoneTap {
    static func block(_ sink: @escaping @Sendable (AVAudioPCMBuffer) -> Void,
                      monoFormat: AVAudioFormat, processedInput: Bool, echo: PlaybackEchoReference?, envelope: OSAllocatedUnfairLock<WaveformHistory>, activity: OSAllocatedUnfairLock<MicrophoneSample>) -> AVAudioNodeTapBlock {
        { buffer, time in
            guard buffer.frameLength > 0, let channels = buffer.floatChannelData else { return }
            var source = channels[0]
            if !processedInput && buffer.format.channelCount > 1 {
                // Raw interfaces can carry the mic on a channel other than the first.
                // VoiceProcessingIO also exports reference channels; never select those.
                var strongest: Float = -1
                for channel in 0..<Int(buffer.format.channelCount) {
                    let signal = buffer.format.isInterleaved ? channels[0] + channel : channels[channel]
                    var power: Float = 0
                    vDSP_svesq(signal, vDSP_Stride(buffer.stride), &power, vDSP_Length(buffer.frameLength))
                    if power > strongest { strongest = power; source = signal }
                }
            }
            // VoiceProcessingIO can expose extra channels on macOS. Transcribe the
            // same microphone samples that drive the input level and endpoint detector.
            let voice: AVAudioPCMBuffer
            let reference = echo?.recentSamples(at: time)
            if buffer.format.channelCount == 1 && reference == nil {
                voice = buffer
            } else {
                guard let mono = AVAudioPCMBuffer(pcmFormat: monoFormat, frameCapacity: buffer.frameLength),
                      let target = mono.floatChannelData?[0] else { return }
                mono.frameLength = buffer.frameLength
                if buffer.stride == 1 {
                    target.update(from: source, count: Int(buffer.frameLength))
                } else {
                    for i in 0..<Int(buffer.frameLength) { target[i] = source[i * buffer.stride] }
                }
                voice = mono
            }
            if let reference { PlaybackEchoReference.attenuate(voice, reference: reference) }
            guard let samples = voice.floatChannelData?[0] else { return }
            var rms: Float = 0
            vDSP_rmsqv(samples, 1, &rms, vDSP_Length(buffer.frameLength))
            let level = rms
            let now = ContinuousClock.now
            activity.withLock { $0.record(level, at: now) }
            envelope.withLockUnchecked {
                $0.record(samples, count: Int(voice.frameLength), sampleRate: voice.format.sampleRate, at: now)
            }
            sink(voice)
        }
    }
}
