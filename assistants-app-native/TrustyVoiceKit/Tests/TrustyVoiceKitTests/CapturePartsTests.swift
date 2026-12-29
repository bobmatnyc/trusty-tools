import AVFAudio
import os
import Testing
@testable import TrustyVoiceKit

@Suite(.timeLimit(.minutes(1)))
struct CapturePartsTests {
    private func tone(frames: Int, rate: Double) -> AVAudioPCMBuffer {
        buffer((0..<frames).map { Float(sin(2 * .pi * 440 * Double($0) / rate)) }, rate: rate)
    }

    @Test(arguments: [8_000.0, 24_000, 44_100, 48_000])
    func flushReturnsTheHeldTail(rate: Double) throws {
        var resampler = SpeechResampler()
        let body = try resampler.convert(tone(frames: Int(rate), rate: rate))
        let tail = try resampler.flush()
        #expect(!tail.isEmpty)
        #expect(abs(body.count + tail.count - 16_000) <= 1)
        #expect(try resampler.flush().isEmpty)
    }

    @Test func formatChangeKeepsTheOldTail() throws {
        var resampler = SpeechResampler()
        var frames = try resampler.convert(tone(frames: 48_000, rate: 48_000)).count
        frames += try resampler.convert(tone(frames: 24_000, rate: 24_000)).count
        frames += try resampler.convert(tone(frames: 16_000, rate: 16_000)).count
        #expect(abs(frames - 48_000) <= 1)
    }

    @Test func drainWaitsForAudioPastTheStopPoint() {
        let results = OSAllocatedUnfairLock<[Bool]>(initialState: [])
        let drain = TailDrain()
        drain.wait(until: 100, timeout: .seconds(30)) { value in results.withLock { $0.append(value) } }
        drain.received(until: 99)
        #expect(results.withLock { $0 } == [])
        drain.received(until: 100)
        drain.received(until: 200)
        #expect(results.withLock { $0 } == [true])
    }

    @Test func drainTimesOut() async {
        let drain = TailDrain()
        let result = await withCheckedContinuation { continuation in
            drain.wait(until: .max, timeout: .milliseconds(20)) { continuation.resume(returning: $0) }
        }
        #expect(result == false)
    }

    @Test func stoppedMicrophoneCannotCompleteTheTail() async {
        // Never started, so no audio hardware is opened.
        let microphone = MicrophoneSource(policy: .appOwned)
        let complete = await withCheckedContinuation { continuation in
            microphone.drain { continuation.resume(returning: $0) }
        }
        #expect(complete == false)
    }

    private final class FakeSession: AudioSessionControl {
        var calls: [String] = []
        func setCategory(_ category: AVAudioSession.Category, mode: AVAudioSession.Mode,
                         options: AVAudioSession.CategoryOptions) {
            calls.append("\(category.rawValue) \(mode.rawValue) \(options.rawValue)")
        }
        func setActive(_ active: Bool, options: AVAudioSession.SetActiveOptions) {
            calls.append("active \(active) \(options.rawValue)")
        }
    }

    @Test func managedSessionUsesTheChosenConfiguration() throws {
        let session = FakeSession()
        let options: AVAudioSession.CategoryOptions = [.defaultToSpeaker, .allowBluetoothHFP]
        let policy = AudioSessionPolicy.managed(.init(category: .playAndRecord, mode: .voiceChat, options: options))
        try policy.activate(session)
        try policy.release(session)
        let category = AVAudioSession.Category.playAndRecord.rawValue, mode = AVAudioSession.Mode.voiceChat.rawValue
        let notify = AVAudioSession.SetActiveOptions.notifyOthersOnDeactivation.rawValue
        #expect(session.calls == ["\(category) \(mode) \(options.rawValue)", "active true 0", "active false \(notify)"])
    }

    @Test func appOwnedSessionIsNeverTouched() throws {
        let session = FakeSession()
        try AudioSessionPolicy.appOwned.activate(session)
        try AudioSessionPolicy.appOwned.release(session)
        #expect(session.calls.isEmpty)
    }

    private func observe(_ notes: [Notification]) -> [String] {
        let center = NotificationCenter()
        let events = OSAllocatedUnfairLock<[String]>(initialState: [])
        let observer = SessionObserver(center: center) { event in
            let text = switch event {
            case .interruptionBegan: "began"
            case .interruptionEnded(let resume): "ended \(resume)"
            case .routeChanged(let reason): "route \(reason.rawValue)"
            case .mediaServicesReset: "reset"
            case .buffer, .configurationChanged: "unexpected"
            }
            events.withLock { $0.append(text) }
        }
        withExtendedLifetime(observer) { notes.forEach(center.post) }
        return events.withLock { $0 }
    }

    @Test func sessionNotificationsBecomeEvents() {
        let type = AVAudioSessionInterruptionTypeKey, option = AVAudioSessionInterruptionOptionKey
        let interruption = AVAudioSession.interruptionNotification
        let events = observe([
            Notification(name: interruption, userInfo: [type: AVAudioSession.InterruptionType.began.rawValue]),
            Notification(name: interruption, userInfo: [
                type: AVAudioSession.InterruptionType.ended.rawValue,
                option: AVAudioSession.InterruptionOptions.shouldResume.rawValue
            ]),
            Notification(name: interruption, userInfo: [type: AVAudioSession.InterruptionType.ended.rawValue]),
            Notification(name: AVAudioSession.routeChangeNotification, userInfo: [
                AVAudioSessionRouteChangeReasonKey: AVAudioSession.RouteChangeReason.oldDeviceUnavailable.rawValue
            ]),
            Notification(name: AVAudioSession.mediaServicesWereResetNotification)
        ])
        #expect(events == ["began", "ended true", "ended false", "route 2", "reset"])
    }

    @Test func unreadableInterruptionCountsAsAPause() {
        #expect(observe([Notification(name: AVAudioSession.interruptionNotification)]) == ["began"])
    }
}
