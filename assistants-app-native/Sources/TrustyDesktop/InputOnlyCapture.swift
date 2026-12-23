import Accelerate
import os
import AudioToolbox
import AVFoundation
import CoreMedia

/// An input-only capture session does not need the microphone and speakers to
/// start together. All session start/stop operations run on the same queue.
final class InputOnlyCapture: NSObject, AVCaptureAudioDataOutputSampleBufferDelegate, @unchecked Sendable {
    static let format = AVAudioFormat(standardFormatWithSampleRate: 16_000, channels: 1)!
    let deviceName: String
    private let session = AVCaptureSession()
    private let queue = DispatchQueue(label: "Trusty.input-only.capture")
    private let tap: AVAudioNodeTapBlock

    init(tap: @escaping AVAudioNodeTapBlock) throws {
        self.tap = tap
        guard let device = AVCaptureDevice.default(for: .audio) else { throw ChatError("No default microphone is available.") }
        deviceName = device.localizedName
        super.init()
        let input = try AVCaptureDeviceInput(device: device)
        let output = AVCaptureAudioDataOutput()
        output.audioSettings = [
            AVFormatIDKey: kAudioFormatLinearPCM, AVSampleRateKey: Self.format.sampleRate,
            AVNumberOfChannelsKey: 1, AVLinearPCMBitDepthKey: 32, AVLinearPCMIsFloatKey: true,
            AVLinearPCMIsBigEndianKey: false
        ]
        guard session.canAddInput(input), session.canAddOutput(output) else { throw ChatError("Couldn’t open the default microphone.") }
        session.addInput(input)
        session.addOutput(output)
        output.setSampleBufferDelegate(self, queue: DispatchQueue(label: "Trusty.input-only.samples"))
    }

    func start() { queue.async { self.session.startRunning() } }
    func stop() { queue.async { if self.session.isRunning { self.session.stopRunning() } } }

    func captureOutput(_ output: AVCaptureOutput, didOutput sample: CMSampleBuffer, from connection: AVCaptureConnection) {
        let frames = CMSampleBufferGetNumSamples(sample)
        guard frames > 0, let buffer = AVAudioPCMBuffer(pcmFormat: Self.format, frameCapacity: AVAudioFrameCount(frames)) else { return }
        buffer.frameLength = AVAudioFrameCount(frames)
        guard CMSampleBufferCopyPCMDataIntoAudioBufferList(sample, at: 0, frameCount: Int32(frames),
                                                           into: buffer.mutableAudioBufferList) == noErr else { return }
        tap(buffer, AVAudioTime(hostTime: mach_absolute_time()))
    }
}

/// Opens the selected input directly when AVCaptureSession starts without delivering samples.
final class DirectMicrophoneCapture {
    private var queue: AudioQueueRef?
    let deviceName: String

    init(makeTap: (AVAudioFormat) throws -> AVAudioNodeTapBlock) throws {
        guard let device = AVCaptureDevice.default(for: .audio),
              let stream = device.activeFormat.formatDescription.audioStreamBasicDescription,
              let format = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: stream.mSampleRate,
                                         channels: stream.mChannelsPerFrame, interleaved: true) else {
            throw ChatError("No microphone input is available.")
        }
        deviceName = device.localizedName
        let tap = try makeTap(format)
        var description = format.streamDescription.pointee
        let bytesPerFrame = description.mBytesPerFrame
        let callbackQueue = DispatchQueue(label: "Trusty.direct-microphone")
        var handle: AudioQueueRef?
        try check(AudioQueueNewInputWithDispatchQueue(&handle, &description, 0, callbackQueue) {
            queue, packet, _, _, _ in
            let frames = packet.pointee.mAudioDataByteSize / bytesPerFrame
            if frames > 0, let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frames),
               let samples = pcm.floatChannelData?[0] {
                pcm.frameLength = frames
                memcpy(samples, packet.pointee.mAudioData, Int(frames * bytesPerFrame))
                tap(pcm, AVAudioTime(hostTime: mach_absolute_time()))
            }
            AudioQueueEnqueueBuffer(queue, packet, 0, nil)
        })
        guard let handle else { throw ChatError("Couldn’t open \(deviceName).") }
        queue = handle
        do {
            var uid = device.uniqueID as CFString
            let status = withUnsafePointer(to: &uid) {
                AudioQueueSetProperty(handle, kAudioQueueProperty_CurrentDevice, $0, UInt32(MemoryLayout<CFString>.size))
            }
            try check(status)
            for _ in 0..<3 {
                var packet: AudioQueueBufferRef?
                try check(AudioQueueAllocateBuffer(handle, 1024 * bytesPerFrame, &packet))
                guard let packet else { throw ChatError("Couldn’t allocate microphone input.") }
                try check(AudioQueueEnqueueBuffer(handle, packet, 0, nil))
            }
            try check(AudioQueueStart(handle, nil))
        } catch {
            stop()
            throw error
        }
    }

    private func check(_ status: OSStatus) throws {
        guard status == noErr else { throw ChatError("Couldn’t start \(deviceName) (Core Audio \(status)).") }
    }

    func stop() {
        if let queue { AudioQueueDispose(queue, true) }
        queue = nil
    }

    deinit { stop() }
}

/// Keeps a short local lead-in until a nearby voice continues through a playback pause.
final class InterruptionInput {
    private struct State {
        var packets: [(AVAudioPCMBuffer, AVAudioTime)] = []
        var frames: UInt32 = 0
        var lastSignal: ContinuousClock.Instant?
        var limit = 0.25
        var receiver: AVAudioNodeTapBlock?
    }
    private let state = OSAllocatedUnfairLock(uncheckedState: State())
    let activity: DeviceVoiceActivity
    private var input: DirectMicrophoneCapture?
    private(set) var format: AVAudioFormat?

    init?() {
        guard let activity = DeviceVoiceActivity() else { return nil }
        self.activity = activity
        let state = self.state
        do {
            input = try DirectMicrophoneCapture { format in
                self.format = format
                return { packet, time in
                    state.withLockUnchecked { buffer in
                        if let receiver = buffer.receiver { receiver(packet, time); return }
                        if let data = packet.floatChannelData?[0] {
                            var rms: Float = 0
                            let count = Int(packet.frameLength) * Int(format.channelCount)
                            vDSP_rmsqv(data, 1, &rms, vDSP_Length(count))
                            if rms > 0.009 { buffer.lastSignal = .now }
                        }
                        buffer.packets.append((packet, time))
                        buffer.frames += packet.frameLength
                        while Double(buffer.frames) > format.sampleRate * buffer.limit, buffer.packets.count > 1 {
                            buffer.frames -= buffer.packets.removeFirst().0.frameLength
                        }
                    }
                }
            }
        } catch { return nil }
    }

    var lastSignal: ContinuousClock.Instant? { state.withLockUnchecked { $0.lastSignal } }

    func holdBeginning(_ hold: Bool) {
        state.withLockUnchecked { $0.limit = hold ? 2.5 : 0.25 }
    }

    func recognize(with tap: @escaping AVAudioNodeTapBlock) {
        state.withLockUnchecked {
            for (packet, time) in $0.packets { tap(packet, time) }
            $0.packets.removeAll()
            $0.frames = 0
            $0.receiver = tap
        }
    }
}
