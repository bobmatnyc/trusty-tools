import AppKit
import AVFAudio
import CoreAudio
import Darwin

/// Why: only the sound of the chosen app may be recorded, and the user goes on hearing it.
/// What: a process tap of Core Audio for the chosen app, and the default microphone; in person the microphone alone.
/// No ScreenCaptureKit. The calls can
/// block, so they run on one queue in the order in which they were made; a `stop` ends an earlier `start`.
/// Test: by hand on a Mac; `FakeCapture` stands in for it in tests.
@MainActor final class SystemMeetingCapture: MeetingCapture {
    private let machine = CaptureMachine()
    private var app: MeetingApp?
    private var activity: (any NSObjectProtocol)?

    func apps() async -> [MeetingApp] {
        let paths = await machine.run { $0.appsWithMicrophone() }
        let page = URL(string: "https://example.com")
        let browsers = Set((page.map { NSWorkspace.shared.urlsForApplications(toOpen: $0) } ?? []).map(\.realPath))
        return paths.map { path in
            let name = FileManager.default.displayName(atPath: path)
            return MeetingApp(id: path, name: name.hasSuffix(".app") ? String(name.dropLast(4)) : name,
                              isBrowser: browsers.contains(URL(filePath: path).realPath))
        }
        .sorted { $0.name.localizedCompare($1.name) == .orderedAscending }
    }

    func start(_ app: MeetingApp, output: @escaping @Sendable (TimedSound) -> Void) async throws {
        self.app = app
        // A dark screen ends the recording, so it must not go dark by itself while people only talk.
        activity = ProcessInfo.processInfo.beginActivity(options: [.userInitiated, .idleDisplaySleepDisabled],
                                                         reason: "Recording a meeting")
        let result: Result<Void, any Error> = await machine.run { machine in Result { try machine.start(app.id, output) } }
        try result.get()
    }

    func check() async -> CaptureStatus {
        guard let app else { return CaptureStatus(appRuns: false, appPlays: false, lost: nil) }
        let path = URL(filePath: app.id).realPath
        let runs = NSWorkspace.shared.runningApplications.contains { !$0.isTerminated && $0.bundleURL?.realPath == path }
            || app.isInPerson
        let (plays, lost) = await machine.run { $0.check() }
        return CaptureStatus(appRuns: runs, appPlays: plays, lost: lost)
    }

    func reopenOthers() async { await machine.run { $0.reopenTap() } }

    func stop() async {
        if let activity { ProcessInfo.processInfo.endActivity(activity) }
        activity = nil
        app = nil
        await machine.run { $0.stop() }
    }
}

private extension URL {
    /// Two URLs of one app can differ in a link, and in the slash at the end.
    var realPath: String {
        let path = resolvingSymlinksInPath().path(percentEncoded: false)
        return path.count > 1 && path.hasSuffix("/") ? String(path.dropLast()) : path
    }
}

/// Everything here runs on `queue`.
private final class CaptureMachine: @unchecked Sendable {
    /// Failed looks in a row, one a second, until a track counts as lost.
    private static let patience = 5
    private let queue = DispatchQueue(label: "io.trusty.voice.mac.meeting", qos: .userInitiated)
    private var app: String?
    private var output: (@Sendable (TimedSound) -> Void)?
    private var microphone: DeviceReader?
    private var tap: AppTap?
    private var microphoneFailures = 0, tapFailures = 0

    func run<Value: Sendable>(_ body: @escaping @Sendable (CaptureMachine) -> Value) async -> Value {
        await withCheckedContinuation { done in queue.async { done.resume(returning: body(self)) } }
    }

    func appsWithMicrophone() -> [String] {
        let found = processes().filter { (try? $0.process.isRunningInput) == true }.map { $0.owner }
        return Set(found).filter { $0 != Bundle.main.bundlePath }.sorted()
    }

    func start(_ app: String, _ output: @escaping @Sendable (TimedSound) -> Void) throws {
        stop()
        self.app = app
        self.output = output
        do {
            microphone = try openMicrophone(output)
            if !app.isEmpty { tap = try AppTap(processes(of: app), output) }
        } catch {
            stop()
            throw error
        }
    }

    func stop() {
        microphone?.close()
        tap?.close()
        (microphone, tap, app, output) = (nil, nil, nil, nil)
        (microphoneFailures, tapFailures) = (0, 0)
    }

    /// A device that changed is opened again; the writer fills the time between with silence.
    func check() -> (plays: Bool, lost: MeetingTrack?) {
        guard let app, let output else { return (false, nil) }
        let current = processes(of: app)
        if microphone?.isGood(defaultInput) != true {
            microphone?.close()
            microphone = try? openMicrophone(output)
        }
        microphoneFailures = microphone == nil ? microphoneFailures + 1 : 0
        if !app.isEmpty, tap?.follow(current) != true {
            tap?.close()
            tap = try? AppTap(current, output)
        }
        tapFailures = !app.isEmpty && tap == nil ? tapFailures + 1 : 0
        let lost: MeetingTrack? = microphoneFailures >= Self.patience ? .me : tapFailures >= Self.patience ? .others : nil
        return (current.contains { (try? $0.isRunningOutput) == true }, lost)
    }

    /// If it cannot be opened, `check` tries again and counts.
    func reopenTap() {
        guard let app, !app.isEmpty, let output else { return }
        tap?.close()
        tap = try? AppTap(processes(of: app), output)
    }

    private var defaultInput: AudioHardwareDevice? { try? AudioHardwareSystem.shared.defaultInputDevice }

    private func openMicrophone(_ output: @escaping @Sendable (TimedSound) -> Void) throws -> DeviceReader {
        guard let device = defaultInput else { throw AudioHardwareError(kAudioHardwareBadDeviceError) }
        return try DeviceReader(device, track: .me, output: output)
    }

    private func processes(of app: String) -> [AudioHardwareProcess] {
        processes().filter { $0.owner == app }.map { $0.process }
    }

    /// Those of which the app is certain.
    private func processes() -> [(process: AudioHardwareProcess, owner: String)] {
        ((try? AudioHardwareSystem.shared.processes) ?? []).compactMap { process in
            guard let pid = try? process.pid, pid > 0 else { return nil }
            var path = [UInt8](repeating: 0, count: 4 * Int(MAXPATHLEN))
            let length = proc_pidpath(pid, &path, UInt32(path.count))
            guard length > 0, let owner = MeetingApp.owner(ofProgram: String(decoding: path.prefix(Int(length)), as: UTF8.self)) else { return nil }
            return (process, owner)
        }
    }
}

/// The sound of some processes. It is not muted, so they stay audible.
private final class AppTap {
    private let tap: AudioHardwareTap
    private let device: AudioHardwareAggregateDevice
    private let reader: DeviceReader
    private var tapped: [AudioObjectID]

    init(_ processes: [AudioHardwareProcess], _ output: @escaping @Sendable (TimedSound) -> Void) throws {
        let system = AudioHardwareSystem.shared
        tapped = processes.map(\.id).sorted()
        let description = CATapDescription(monoMixdownOfProcesses: tapped)
        description.name = "Trusty Voice meeting"
        description.isPrivate = true
        description.muteBehavior = .unmuted
        guard let tap = try system.makeProcessTap(description: description) else {
            throw AudioHardwareError(kAudioHardwareUnspecifiedError)
        }
        do {
            // Only a device can be read. This one has nothing but the tap, and no other app sees it. Without an output
            // device in it, a change of the headphones does not touch it.
            let uid = try tap.uid
            guard let device = try system.makeAggregateDevice(description: [
                kAudioAggregateDeviceNameKey: "Trusty Voice meeting", kAudioAggregateDeviceUIDKey: UUID().uuidString,
                kAudioAggregateDeviceIsPrivateKey: true, kAudioAggregateDeviceTapListKey: [[kAudioSubTapUIDKey: uid]]
            ]) else { throw AudioHardwareError(kAudioHardwareUnspecifiedError) }
            do { reader = try DeviceReader(device, track: .others, output: output) } catch {
                try? system.destroyAggregateDevice(device)
                throw error
            }
            self.tap = tap
            self.device = device
        } catch {
            try? system.destroyProcessTap(tap)
            throw error
        }
    }

    /// An app can start a new helper at any time. False when the tap must be made again.
    func follow(_ processes: [AudioHardwareProcess]) -> Bool {
        guard reader.isGood(device) else { return false }
        let now = processes.map(\.id).sorted()
        guard now != tapped else { return true }
        do {
            let description = try tap.description
            description.processes = now
            try tap.setDescription(description)
            tapped = now
            return true
        } catch {
            return false
        }
    }

    func close() {
        reader.close()
        try? AudioHardwareSystem.shared.destroyAggregateDevice(device)
        try? AudioHardwareSystem.shared.destroyProcessTap(tap)
    }
}

/// Reads one device, and gives each piece its time.
private final class DeviceReader {
    private let device: AudioHardwareDevice
    private let rate: Double
    private var procedure: AudioDeviceIOProcID?

    init(_ device: AudioHardwareDevice, track: MeetingTrack, output: @escaping @Sendable (TimedSound) -> Void) throws {
        self.device = device
        let rate = try device.nominalSampleRate
        self.rate = rate
        guard rate > 0 else { throw AudioHardwareError(kAudioHardwareUnspecifiedError) }
        let queue = DispatchQueue(label: "io.trusty.voice.mac.meeting.\(track.rawValue)", qos: .userInteractive)
        let block: AudioDeviceIOBlock = { @Sendable _, input, time, _, _ in
            let samples = Self.mono(input)
            guard !samples.isEmpty else { return }
            let time = time.pointee
            let start = time.mFlags.contains(.hostTimeValid) ? AVAudioTime.seconds(forHostTime: time.mHostTime) : nil
            output(TimedSound(track: track, samples: samples, rate: rate, start: start, arrival: SoundClock.now))
        }
        try Self.check(AudioDeviceCreateIOProcIDWithBlock(&procedure, device.id, queue, block))
        do { try Self.check(AudioDeviceStart(device.id, procedure)) } catch {
            close()
            throw error
        }
    }

    /// `wanted` is the device that should be read now.
    func isGood(_ wanted: AudioHardwareDevice?) -> Bool {
        wanted?.id == device.id && (try? device.isAlive) == true && (try? device.nominalSampleRate) == rate
    }

    func close() {
        guard let procedure else { return }
        AudioDeviceStop(device.id, procedure)
        AudioDeviceDestroyIOProcID(device.id, procedure)
        self.procedure = nil
    }

    private static func check(_ status: OSStatus) throws { if status != noErr { throw AudioHardwareError(status) } }

    /// The mean of all channels. Core Audio gives 32-bit floating point here, whatever the device uses.
    private static func mono(_ list: UnsafePointer<AudioBufferList>) -> [Float] {
        let buffers = UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: list)).filter { $0.mData != nil && $0.mNumberChannels > 0 }
        let channels = buffers.reduce(0) { $0 + Int($1.mNumberChannels) }
        let frames = buffers.map { Int($0.mDataByteSize) / MemoryLayout<Float>.size / Int($0.mNumberChannels) }.min() ?? 0
        guard channels > 0, frames > 0 else { return [] }
        var mono = [Float](repeating: 0, count: frames)
        for buffer in buffers {
            guard let data = buffer.mData?.assumingMemoryBound(to: Float.self) else { continue }
            let step = Int(buffer.mNumberChannels)
            for frame in 0..<frames {
                for channel in 0..<step { mono[frame] += data[frame * step + channel] / Float(channels) }
            }
        }
        return mono
    }
}
