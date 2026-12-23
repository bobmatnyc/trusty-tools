import CoreAudio
import Foundation
import os

/// Core Audio classifies near-end speech using the current output as its echo reference.
final class DeviceVoiceActivity {
    private let device: AudioDeviceID
    private let listener: AudioObjectPropertyListenerBlock
    private var enabledHere = false
    private var registered = false
    private let queue = DispatchQueue(label: "Trusty.voice-activity")
    private let evidence = OSAllocatedUnfairLock(initialState: (onset: ContinuousClock.Instant?.none, last: ContinuousClock.Instant?.none))

    var voiceBegan: ContinuousClock.Instant? { evidence.withLock { $0.onset } }

    var lastVoice: ContinuousClock.Instant? {
        evidence.withLock {
            let now = ContinuousClock.now
            if let onset = $0.onset, onset.duration(to: now) >= .milliseconds(75) { return now }
            return $0.last
        }
    }

    init?() {
        func address(_ selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
            AudioObjectPropertyAddress(mSelector: selector, mScope: kAudioObjectPropertyScopeInput, mElement: 0)
        }
        var source = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDefaultInputDevice,
                                                mScope: kAudioObjectPropertyScopeGlobal, mElement: 0)
        var input: UInt32 = 0
        var size: UInt32 = 4
        guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &source, 0, nil, &size, &input) == noErr else { return nil }
        device = input
        var enable = address(kAudioDevicePropertyVoiceActivityDetectionEnable)
        var previous: UInt32 = 0
        guard AudioObjectGetPropertyData(device, &enable, 0, nil, &size, &previous) == noErr else { return nil }
        let id = device
        let evidence = self.evidence
        let readState: @Sendable () -> Void = {
            var property = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyVoiceActivityDetectionState,
                                                      mScope: kAudioObjectPropertyScopeInput, mElement: 0)
            var value: UInt32 = 0
            var size: UInt32 = 4
            guard AudioObjectGetPropertyData(id, &property, 0, nil, &size, &value) == noErr else { return }
            let active = value != 0
            evidence.withLock {
                let now = ContinuousClock.now
                if active {
                    if $0.onset == nil { $0.onset = now }
                } else if let onset = $0.onset {
                    if onset.duration(to: now) >= .milliseconds(75) { $0.last = now }
                    $0.onset = nil
                }
            }
        }
        listener = { _, _ in readState() }
        var state = address(kAudioDevicePropertyVoiceActivityDetectionState)
        guard AudioObjectAddPropertyListenerBlock(id, &state, queue, listener) == noErr else { return nil }
        registered = true
        if previous == 0 {
            var on: UInt32 = 1
            guard AudioObjectSetPropertyData(id, &enable, 0, nil, 4, &on) == noErr else {
                return nil
            }
            enabledHere = true
        }
        readState()
    }

    deinit {
        var state = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyVoiceActivityDetectionState,
                                              mScope: kAudioObjectPropertyScopeInput, mElement: 0)
        if registered { AudioObjectRemovePropertyListenerBlock(device, &state, queue, listener) }
        if enabledHere {
            state.mSelector = kAudioDevicePropertyVoiceActivityDetectionEnable
            var off: UInt32 = 0
            AudioObjectSetPropertyData(device, &state, 0, nil, 4, &off)
        }
    }
}
