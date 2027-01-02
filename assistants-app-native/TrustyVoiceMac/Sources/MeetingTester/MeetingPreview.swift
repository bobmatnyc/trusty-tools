import Foundation
import LocalSpeech
import Observation

/// The engine of the preview, real or fake.
public struct PreviewEngine: Sendable {
    /// The model is on this Mac. Loads and downloads nothing.
    let isHere: @MainActor () async -> Bool
    /// A new loop for one track. All of them have the one model of the app.
    let makeLoop: @MainActor () -> any RollingTranscriber

    public init(isHere: @escaping @MainActor () async -> Bool, makeLoop: @escaping @MainActor () -> any RollingTranscriber) {
        self.isHere = isHere
        self.makeLoop = makeLoop
    }
}

/// Why: the user wants to read along in a meeting. The recording is worth more than this text.
/// What: the text of the running recording, from a copy of its sound: one loop for each track, their words in one order of
/// time. It is in memory only and goes with the end of the recording, without a final pass. Without the model it is not
/// there. After a failure it says so once, and does not try again before the next recording. It never calls the recorder.
/// The user can hide the words, for example while the screen is shared; the loops go on, so nothing is missing afterwards.
/// Test: `MeetingPreviewTests`, `MeetingWithPreviewTests`
@MainActor @Observable public final class MeetingPreview {
    /// Words that stay as they are. A line of the other track can still come before them.
    struct Line: Identifiable, Equatable {
        let track: MeetingTrack
        let segment: Segment
        var id: String { "\(track.rawValue)-\(segment.id)" }
    }
    /// The words after the last line of a track, which can still change.
    struct Rest: Identifiable, Equatable {
        let track: MeetingTrack
        let text: String
        /// About when they began, in seconds of the recording.
        let since: Double
        var id: MeetingTrack { track }
    }

    nonisolated static let failureLine = "Live text stopped. The recording goes on."
    /// The sound for a loop for three hours, 230 MB an hour, in a temporary file.
    nonisolated static let trackBytes: Int64 = 700_000_000
    /// Below this it gives its files back, long before the recording must end for lack of space.
    nonisolated static let endBytes: Int64 = 2 * MeetingTesterModel.endBytes
    /// macOS needs a moment to free the files.
    nonisolated static let freeingSeconds = 5.0

    private(set) var lines: [Line] = []
    /// By their begin, at most one for each track.
    private(set) var rests: [Rest] = []
    /// The user's click. Each recording begins with the words in view.
    private(set) var isHidden = false
    private(set) var isRunning = false
    private(set) var hasStopped = false
    /// False for a meeting in person: nobody knows who speaks.
    private(set) var hasLabels = false

    @ObservationIgnored private let engine: PreviewEngine?
    @ObservationIgnored private let now: @MainActor () -> Double
    @ObservationIgnored private let freeBytes: @MainActor () -> Int64?
    /// Changes with each start and end, so that nothing late counts for the next recording.
    @ObservationIgnored private var number = 0
    @ObservationIgnored private var beginning = 0.0
    @ObservationIgnored private var stoppedAt: Double?
    @ObservationIgnored private var copy: MeetingCopy?
    @ObservationIgnored private var loops: [any RollingTranscriber] = []
    @ObservationIgnored private var following: Task<Void, Never>?

    init(engine: PreviewEngine?, now: @escaping @MainActor () -> Double, freeBytes: @escaping @MainActor () -> Int64?) {
        self.engine = engine
        self.now = now
        self.freeBytes = freeBytes
    }

    var isShown: Bool { isRunning || hasStopped }
    /// What may be on the screen; the view draws no other words.
    var shownLines: [Line] { isHidden ? [] : lines }
    var shownRests: [Rest] { isHidden ? [] : rests }
    /// The title of the button, which VoiceOver reads too.
    var hideTitle: String { isHidden ? "Show Preview" : "Hide Preview" }
    func hideOrShow() { isHidden.toggle() }

    /// Its files were there until a moment ago, so what macOS says about free space may be old.
    var isFreeingSpace: Bool { stoppedAt.map { now() - $0 < Self.freeingSeconds } ?? false }

    // MARK: What the recorder tells

    /// Returns at once. The answer takes the sound from the first piece on, also while the engine is still looked for.
    func begin(start: Double, maximumSeconds: Double, tracks: [MeetingTrack]) -> MeetingCopy? {
        forget()
        guard let engine, let copy = try? MeetingCopy(start: start, maximumSeconds: maximumSeconds, tracks: tracks) else { return nil }
        self.copy = copy
        beginning = start
        hasLabels = tracks.count > 1
        let mine = number
        Task { [weak self] in
            let isHere = await engine.isHere()
            guard let self, self.number == mine else { return }
            if isHere { self.run(engine, copy) } else { self.close() }
        }
        return copy
    }

    /// About once a second.
    func look() {
        guard isRunning, let copy else { return }
        // What macOS does not tell counts as too little.
        guard (freeBytes() ?? 0) >= Self.endBytes else { return stop() }
        guard following == nil else { return }
        let mine = number, now = now()
        following = Task { [weak self] in
            let isWhole = await copy.follow(to: now)
            guard let self, self.number == mine else { return }
            self.following = nil
            if !isWhole { self.stop() }
        }
    }

    /// The recording is over, and its words leave the screen.
    func forget() {
        close()
        (lines, rests, isHidden, hasStopped, stoppedAt) = ([], [], false, false, nil)
    }

    // MARK: Loops

    private func run(_ engine: PreviewEngine, _ copy: MeetingCopy) {
        isRunning = true
        let needed = MeetingTesterModel.startBytes + Int64(copy.sounds.count) * Self.trackBytes
        guard (freeBytes() ?? 0) >= needed else { return stop() }
        let mine = number
        for (track, sound) in copy.sounds {
            let loop = engine.makeLoop()
            loops.append(loop)
            let events = loop.start(sound)
            Task { [weak self] in
                for await event in events {
                    guard let self, self.number == mine else { return }
                    self.show(event, of: track)
                }
                if let self, self.number == mine { self.stop() }
            }
        }
    }

    private func show(_ event: TranscriptEvent, of track: MeetingTrack) {
        switch event {
        case .started: break
        case .update(let confirmed, let provisional):
            confirmed.forEach { insert(Line(track: track, segment: $0)) }
            let old = rests.first { $0.track == track }
            rests.removeAll { $0.track == track }
            guard !provisional.isEmpty else { return }
            rests.append(Rest(track: track, text: provisional, since: confirmed.last?.end ?? old?.since ?? now() - beginning))
            rests.sort { ($0.since, $0.track == .me ? 0 : 1) < ($1.since, $1.track == .me ? 0 : 1) }
        // Nobody here asks for a final text, so each of them is an end that the user did not want.
        case .final, .failed, .cancelled: stop()
        }
    }

    /// From the end, because it is nearly always there. With the same start the user goes first.
    private func insert(_ line: Line) {
        var place = lines.count
        while place > 0 {
            let before = lines[place - 1]
            let isLater = before.segment.start > line.segment.start
                || (before.segment.start == line.segment.start && before.track == .others && line.track == .me)
            guard isLater else { break }
            place -= 1
        }
        lines.insert(line, at: place)
    }

    /// The recording goes on. The words that are there stay until its end.
    private func stop() {
        guard isRunning else { return }
        close()
        (hasStopped, stoppedAt) = (true, now())
    }

    private func close() {
        number += 1
        following = nil
        isRunning = false
        let old = loops
        loops = []
        old.forEach { $0.cancel() }
        copy?.close()
        copy = nil
    }
}
