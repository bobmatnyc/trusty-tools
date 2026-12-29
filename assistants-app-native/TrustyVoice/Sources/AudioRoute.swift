import AVFAudio
import Observation

/// Why: the package reports a lost audio device but not other route changes, and the user must see both.
/// What: the names of the current input and output, and whether they changed while the microphone was open.
/// It only reads the audio session: it never configures or activates it.
/// When a run ends by an error, the package releases the session before it says so. The route changes then too,
/// while the app still counts the microphone as open. Such a change is not marked: its reason is the category,
/// or it leaves no input. A device that is really lost without a replacement ends the run with its own message.
/// Test: `AudioRouteTests`; real devices need a device test.
@MainActor @Observable
final class AudioRoute {
    /// The kinds of the devices, such as "BluetoothHFP". They hold no names.
    struct Ports {
        var inputs = ["MicrophoneBuiltIn"]
        var outputs = ["Speaker"]
    }

    private(set) var current: String
    private(set) var hasChanged = false
    /// Gets each route change with its reason and kinds of devices, and apart from them the names, for the audio log.
    @ObservationIgnored var note: @MainActor (_ change: String, _ names: String) -> Void = { _, _ in }
    @ObservationIgnored private var isOpen = false
    @ObservationIgnored private let read: @MainActor () -> String
    @ObservationIgnored private let ports: @MainActor () -> Ports
    @ObservationIgnored private var watcher: Task<Void, Never>?

    /// The route of the system.
    convenience init() {
        self.init(center: .default, read: Self.describe,
                  ports: {
                      let route = AVAudioSession.sharedInstance().currentRoute
                      return Ports(inputs: route.inputs.map(\.portType.rawValue), outputs: route.outputs.map(\.portType.rawValue))
                  })
    }

    init(center: NotificationCenter, read: @escaping @MainActor () -> String,
         ports: @escaping @MainActor () -> Ports = { Ports() }) {
        self.read = read
        self.ports = ports
        current = read()
        let (changes, change) = AsyncStream.makeStream(of: AVAudioSession.RouteChangeReason.self)
        // Used by the watcher only, once, at its end.
        nonisolated(unsafe) let token = center.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: nil) { note in
            let value = note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
            change.yield(value.flatMap(AVAudioSession.RouteChangeReason.init(rawValue:)) ?? .unknown)
        }
        watcher = Task { [weak self] in
            for await reason in changes { self?.update(reason) }
            center.removeObserver(token)
        }
    }

    deinit { watcher?.cancel() }

    /// Opening and closing the microphone change the route too; that is no change worth a message.
    func follow(_ state: MicrophoneState) {
        if state == .open, !isOpen { hasChanged = false }
        isOpen = state == .open
        current = read()
    }

    /// The mode that listened is hidden, so nothing is marked until a microphone opens again.
    func forgetChange() {
        hasChanged = false
        isOpen = false
    }

    func update(_ reason: AVAudioSession.RouteChangeReason) {
        let now = read(), ports = ports()
        let isMarked = isOpen && now != current && reason != .categoryChange && !ports.inputs.isEmpty
        if isMarked { hasChanged = true }
        current = now
        note("Route change, reason \(Self.name(of: reason)), microphone \(isOpen ? "open" : "not open"), "
            + "\(isMarked ? "shown" : "not shown") as a changed device. "
            + "Input \(Self.list(ports.inputs)), output \(Self.list(ports.outputs)).", now)
    }

    private static func list(_ values: [String]) -> String { values.isEmpty ? "none" : values.joined(separator: ", ") }

    private static func name(of reason: AVAudioSession.RouteChangeReason) -> String {
        switch reason {
        case .unknown: "unknown"
        case .newDeviceAvailable: "newDeviceAvailable"
        case .oldDeviceUnavailable: "oldDeviceUnavailable"
        case .categoryChange: "categoryChange"
        case .override: "override"
        case .wakeFromSleep: "wakeFromSleep"
        case .noSuitableRouteForCategory: "noSuitableRouteForCategory"
        case .routeConfigurationChange: "routeConfigurationChange"
        @unknown default: "\(reason.rawValue)"
        }
    }

    static func describe() -> String {
        let route = AVAudioSession.sharedInstance().currentRoute
        return "Input: \(list(route.inputs.map(\.portName))). Output: \(list(route.outputs.map(\.portName)))."
    }
}
