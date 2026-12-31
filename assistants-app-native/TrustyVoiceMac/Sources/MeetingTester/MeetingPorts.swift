import FileTranscript
import Foundation

/// An app that uses the microphone now. `id` is the path of its bundle.
public struct MeetingApp: Identifiable, Equatable, Sendable {
    public let id: String
    public let name: String
    /// The sound of all tabs comes together.
    public let isBrowser: Bool

    /// A meeting in one room: the microphone only.
    public static let inPerson = MeetingApp(id: "", name: "In person", isBrowser: false)
    public var isInPerson: Bool { id.isEmpty }

    public init(id: String, name: String, isBrowser: Bool) {
        self.id = id
        self.name = name
        self.isBrowser = isBrowser
    }

    /// Why: helpers play the sound of many apps, and their names say nothing certain about whose they are.
    /// What: the outermost app bundle around a program file. Nil for a shared process of macOS, such as the one that
    /// plays the sound of Safari: nobody can say whose sound that is, so it is never recorded.
    /// Test: `aHelperBelongsToTheAppAroundIt`
    public static func owner(ofProgram path: String) -> String? {
        let parts = path.split(separator: "/")
        // The program itself is the last part, never a bundle.
        guard let index = parts.dropLast().firstIndex(where: { $0.hasSuffix(".app") }) else { return nil }
        return "/" + parts[...index].joined(separator: "/")
    }
}

public enum MeetingTrack: String, Codable, CaseIterable, Sendable { case me, others }

/// A piece of sound of one track, mono. All times are seconds of the one clock of this Mac.
public struct TimedSound: Sendable {
    let track: MeetingTrack
    let samples: [Float]
    let rate: Double
    /// When the first sample was heard; nil when the device does not say.
    let start: Double?
    let arrival: Double

    public init(track: MeetingTrack, samples: [Float], rate: Double, start: Double?, arrival: Double) {
        self.track = track
        self.samples = samples
        self.rate = rate
        self.start = start
        self.arrival = arrival
    }
}

public struct CaptureStatus: Equatable, Sendable {
    let appRuns: Bool
    /// The app sends sound to a device now, which can still be silence.
    let appPlays: Bool
    /// A track that could not be opened again after its device went away.
    let lost: MeetingTrack?

    public init(appRuns: Bool, appPlays: Bool, lost: MeetingTrack?) {
        self.appRuns = appRuns
        self.appPlays = appPlays
        self.lost = lost
    }
}

@MainActor public protocol MeetingCapture: AnyObject {
    /// The apps that use the microphone now, without this one.
    func apps() async -> [MeetingApp]
    /// The microphone, and the sound of this app and its helpers only.
    func start(_ app: MeetingApp, output: @escaping @Sendable (TimedSound) -> Void) async throws
    /// Called once a second. It also follows a changed device or a new helper of the app.
    func check() async -> CaptureStatus
    /// Opens the tap of the app again, because it gives nothing.
    func reopenOthers() async
    /// Safe when not started, and after a `start` that has not returned yet. No sound comes after it.
    func stop() async
}

@MainActor public protocol MeetingPlayer: AnyObject {
    /// All files at the same time.
    func play(_ files: [URL], ended: @escaping @MainActor () -> Void) throws
    func stop()
}

/// The system parts of `MeetingTesterModel`, real or fake.
struct MeetingPorts {
    let capture: any MeetingCapture
    let player: any MeetingPlayer
    /// Asks macOS the first time. Called only after Start.
    let microphoneIsAllowed: @MainActor () async -> Bool
    /// Nil when macOS does not tell.
    let freeBytes: @MainActor () -> Int64?
    /// Seconds of the clock that also gives the sound its times.
    let now: @MainActor () -> Double
    /// Starts the text of a recording.
    let makeText: @MainActor (MeetingTracks) -> Void
    /// Drops the text when it is of a recording in this directory.
    let closeText: @MainActor (URL) -> Void
    let pause: @MainActor (Duration) async -> Void
}
