#if os(macOS)
import CoreAudio
import Foundation
import os

/// Why: the conversation asks often and may never wait for the system.
/// What: `current` returns the last reading at once and orders the next one on a queue of its own. `readNow` waits for a new one.
/// Test: by hand on a Mac; `FakeVoiceAudio` stands in for it in `VoiceOutputTests`.
final class MacOutput: Sendable {
    private struct State {
        var last = VoiceOutput()
        var isReading = false
        /// Counts `readNow`, so that an older reading that ends later does not count.
        var round = 0
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    private let queue = DispatchQueue(label: "TrustyVoiceKit.output", qos: .userInitiated)

    var current: VoiceOutput {
        let (last, isFree, round) = state.withLock { state in
            defer { state.isReading = true }
            return (state.last, !state.isReading, state.round)
        }
        if isFree {
            queue.async { [state] in
                let output = Self.read()
                state.withLock {
                    if $0.round == round { $0.last = output }
                    $0.isReading = false
                }
            }
        }
        return last
    }

    @discardableResult
    func readNow() -> VoiceOutput {
        let output = Self.read()
        state.withLock {
            $0.last = output
            $0.round += 1
        }
        return output
    }

    /// Reads only. A value that the device does not have, or that cannot be read, stays unknown.
    private static func read() -> VoiceOutput {
        let system = AudioObjectID(kAudioObjectSystemObject)
        guard let device: AudioObjectID = value(of: system, kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal, 0)
        else { return VoiceOutput() }
        guard device != kAudioObjectUnknown else { return VoiceOutput(isPresent: false) }
        let isAlive: UInt32? = value(of: device, kAudioDevicePropertyDeviceIsAlive, kAudioObjectPropertyScopeGlobal, 0)
        let mutes: [UInt32] = control(of: device, kAudioDevicePropertyMute)
        let volumes: [Float32] = control(of: device, kAudioDevicePropertyVolumeScalar)
        return VoiceOutput(name: name(of: device), isPresent: isAlive.map { $0 != 0 },
                           isMuted: mutes.isEmpty ? nil : mutes.allSatisfy { $0 != 0 }, volume: volumes.max().map(Double.init))
    }

    /// The control of the whole device, else those of the two stereo channels. Empty unless both have one: a muted
    /// channel says nothing about the other.
    private static func control<T: Numeric & BitwiseCopyable>(of device: AudioObjectID, _ selector: AudioObjectPropertySelector) -> [T] {
        if let whole: T = value(of: device, selector, kAudioObjectPropertyScopeOutput, 0) { return [whole] }
        let channels = stereoChannels(of: device)
        let values = channels.compactMap { value(of: device, selector, kAudioObjectPropertyScopeOutput, $0) as T? }
        return values.count == channels.count ? values : []
    }

    private static func stereoChannels(of device: AudioObjectID) -> [UInt32] {
        var address = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyPreferredChannelsForStereo,
                                                 mScope: kAudioObjectPropertyScopeOutput, mElement: 0)
        var channels: [UInt32] = [1, 2]
        var size = UInt32(channels.count * MemoryLayout<UInt32>.size)
        guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, &channels) == noErr else { return [1, 2] }
        return channels
    }

    private static func value<T: Numeric & BitwiseCopyable>(of object: AudioObjectID, _ selector: AudioObjectPropertySelector,
                                                            _ scope: AudioObjectPropertyScope, _ element: UInt32) -> T? {
        var address = AudioObjectPropertyAddress(mSelector: selector, mScope: scope, mElement: element)
        guard AudioObjectHasProperty(object, &address) else { return nil }
        var value: T = 0
        var size = UInt32(MemoryLayout<T>.size)
        let status = withUnsafeMutablePointer(to: &value) { AudioObjectGetPropertyData(object, &address, 0, nil, &size, $0) }
        return status == noErr ? value : nil
    }

    private static func name(of device: AudioObjectID) -> String? {
        var address = AudioObjectPropertyAddress(mSelector: kAudioObjectPropertyName, mScope: kAudioObjectPropertyScopeGlobal, mElement: 0)
        var name: Unmanaged<CFString>?
        var size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
        let status = withUnsafeMutablePointer(to: &name) { AudioObjectGetPropertyData(device, &address, 0, nil, &size, $0) }
        // The caller owns the name.
        guard status == noErr, let text = name?.takeRetainedValue() as String?, !text.isEmpty else { return nil }
        return text
    }
}
#endif
