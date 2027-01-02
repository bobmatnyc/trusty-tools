import FileTranscript
import Foundation
import VoiceMacCore
@testable import MeetingTester

struct FakeError: Error {}

let zoom = MeetingApp(id: "/Applications/zoom.us.app", name: "zoom.us", isBrowser: false)

@MainActor final class FakeCapture: MeetingCapture {
    var running = [zoom]
    var status = CaptureStatus(appRuns: true, appPlays: true, lost: nil)
    var fails = false
    /// `start` waits until `release`.
    var hangs = false
    private(set) var started: [MeetingApp] = []
    private(set) var stops = 0, reopened = 0
    /// `stop` waits until `releaseStop`.
    var stopHangs = false
    private var heldStop: CheckedContinuation<Void, Never>?
    var isStopping: Bool { heldStop != nil }
    private(set) var output: (@Sendable (TimedSound) -> Void)?
    private var held: CheckedContinuation<Void, Never>?
    var isStarting: Bool { held != nil }

    func release() {
        held?.resume()
        held = nil
    }
    func apps() async -> [MeetingApp] { running }
    func start(_ app: MeetingApp, output: @escaping @Sendable (TimedSound) -> Void) async throws {
        started.append(app)
        self.output = output
        if hangs { await withCheckedContinuation { held = $0 } }
        if fails { throw FakeError() }
    }
    func check() async -> CaptureStatus { status }
    func reopenOthers() async { reopened += 1 }
    func stop() async {
        stops += 1
        if stopHangs { await withCheckedContinuation { heldStop = $0 } }
    }
    func releaseStop() {
        heldStop?.resume()
        heldStop = nil
    }
}

@MainActor final class FakePlayer: MeetingPlayer {
    private(set) var files: [URL] = []
    func play(_ files: [URL], ended: @escaping @MainActor () -> Void) throws { self.files = files }
    func stop() { files = [] }
}

/// A sound file in memory.
final class FakeFile: ChunkFile, @unchecked Sendable {
    var data = Data()
    /// Bytes that fit on the disk.
    var space = Int.max
    var refusesFinish = false
    private(set) var saves: [Int] = []
    private(set) var finished: Int?
    func append(_ new: Data) throws {
        guard data.count + new.count <= space else { throw FakeError() }
        data.append(new)
    }
    func save(dataBytes: Int) throws { saves.append(dataBytes) }
    func finish(dataBytes: Int) throws {
        if refusesFinish { throw FakeError() }
        finished = dataBytes
    }
    var samples: [Int16] { data.withUnsafeBytes { Array($0.bindMemory(to: Int16.self)) } }
}

func sound(_ track: MeetingTrack, _ start: Double, _ seconds: Double, level: Float = 0.5, rate: Double = 16_000) -> TimedSound {
    TimedSound(track: track, samples: [Float](repeating: level, count: Int((seconds * rate).rounded())), rate: rate, start: start,
               arrival: start + seconds)
}

func newFolder() -> URL { URL.temporaryDirectory.appending(path: "meeting-\(UUID().uuidString)", directoryHint: .isDirectory) }

/// The tester with fake devices, a clock that the test moves, and a folder of its own.
@MainActor final class Rig {
    let capture = FakeCapture(), player = FakePlayer(), desk = MicrophoneDesk()
    let store = MeetingStore(root: newFolder())
    private(set) var recorder: MeetingTesterModel!
    var clock = 1_000.0
    var isAllowed = true
    var space: Int64? = 100_000_000_000
    private(set) var texts: [MeetingTracks] = [], closed: [URL] = []

    init(maximumSeconds: Double = 10_800, maximumPieces: Int = 4_000,
         create: @escaping @Sendable (URL) throws -> any ChunkFile = { try WaveFile(creating: $0) },
         words: [GivenWord] = [], live: PreviewEngine? = nil) {
        let none = newFolder()
        let text = FileTranscriptModel(checkIn: none, models: none, checksums: none, locale: .current, given: words)
        recorder = MeetingTesterModel(desk: desk, ports: MeetingPorts(
            capture: capture, player: player, microphoneIsAllowed: { [unowned self] in isAllowed },
            freeBytes: { [unowned self] in space }, now: { [unowned self] in clock },
            makeText: { [unowned self] in texts.append($0) }, closeText: { [unowned self] in closed.append($0) },
            pause: { _ in try? await Task.sleep(for: .seconds(3_600)) }), store: store, text: text, live: live, maximumSeconds: maximumSeconds,
            maximumPieces: maximumPieces, create: create)
    }
    deinit { try? FileManager.default.removeItem(at: store.root) }

    var folders: [String] { (try? FileManager.default.contentsOfDirectory(atPath: store.root.path(percentEncoded: false))) ?? [] }

    /// Real time, because files are written off the main actor. A test fails instead of waiting for ever.
    func wait(until done: () -> Bool) async {
        for _ in 0..<5_000 where !done() { try? await Task.sleep(for: .milliseconds(1)) }
    }
    func ask() async {
        await recorder.settle()
        recorder.choose()
        await wait { recorder.phase == .choosing(capture.running) }
        recorder.pick(zoom)
    }
    func record() async {
        await ask()
        recorder.confirm()
        await wait { recorder.phase == .recording(zoom) }
    }
    /// Sound of one track from now on; the clock does not move.
    func hear(_ track: MeetingTrack, seconds: Double = 1, level: Float = 0.5) {
        capture.output?(sound(track, clock, seconds, level: level))
    }
    func stop() async {
        recorder.stop()
        await recorder.settle()
    }
    /// Both tracks, one second long.
    func recordOne() async {
        await record()
        hear(.me)
        hear(.others, level: 0.25)
        clock += 1
        await stop()
    }
}
