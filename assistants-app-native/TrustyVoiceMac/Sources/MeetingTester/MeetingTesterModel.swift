import AppKit
import FileTranscript
import Foundation
import Observation
import VoiceMacCore

/// The meeting tester: it records a meeting after a notice, and then writes down who said what.
///
/// Why: a meeting has other people in it. Nothing may be recorded without the user's confirmation, none may go on without
/// a sign, and none may end or miss a voice without a word.
/// What: the choice of the app, the notice before each recording, one recording at a time, the list, and the text of a
/// recording. It takes the microphone at `desk` before it opens it, and gives it back after it is closed. A look once a
/// second finds a limit, a full disk, a silent track and a lost device. `run` changes with each start and end;
/// a piece of an older run changes nothing. `preview` gets a copy of the sound, and nothing waits for it.
/// Test: `MeetingTesterModelTests`, `MeetingListTests`, `MeetingWithPreviewTests`
@MainActor @Observable public final class MeetingTesterModel {
    public nonisolated static let maximumHours = 3
    /// Both tracks of three hours are 691 MB, and more than the end limit stays free at the start.
    nonisolated static let startBytes: Int64 = 1_200_000_000
    /// What stays free for the Mac.
    nonisolated static let endBytes: Int64 = 500_000_000
    public nonisolated static let notice = "Tell everyone that you are recording, and record only if they agree. Recording laws differ by place."
    public nonisolated static let browserNote = "The sound of its other tabs is recorded too."
    public nonisolated static let notOffered =
        "Safari and FaceTime cannot be recorded yet, because macOS does not show which sound is theirs."

    public enum Phase: Equatable, Sendable {
        case idle
        case choosing([MeetingApp])
        /// The notice is on the screen.
        case confirming(MeetingApp)
        case starting(MeetingApp), recording(MeetingApp), stopping(MeetingApp)
    }

    public private(set) var phase = Phase.idle
    public private(set) var seconds = 0.0
    public private(set) var warnings: [TrackWarning] = []
    public private(set) var message: MeetingMessage?
    public private(set) var meetings: [SavedMeeting] = []
    public private(set) var playing: SavedMeeting.ID?
    /// The recording whose text `text` holds or makes.
    public private(set) var textOf: SavedMeeting.ID?
    /// What `text` holds, with its names, is in the file beside the sound.
    public private(set) var isTextSaved = false
    /// The recordings with a saved text.
    public private(set) var withText: Set<SavedMeeting.ID> = []
    /// The recordings that ended while the text of another one was being made, until the user makes theirs.
    public private(set) var textNotStarted: Set<SavedMeeting.ID> = []
    /// The text is in front of the list.
    public var isTextShown = false
    /// The recording that the user is asked about.
    public var toDelete: SavedMeeting?

    private struct Session {
        let directory: URL
        let writer: TwoTrackWriter
    }
    /// The words, the speakers and their names, as for an opened recording.
    public let text: FileTranscriptModel
    /// The text while the recording runs. Never kept, and never the text of a recording.
    public let preview: MeetingPreview
    @ObservationIgnored let desk: MicrophoneDesk
    @ObservationIgnored private let ports: MeetingPorts
    @ObservationIgnored private let store: MeetingStore
    @ObservationIgnored private let maximumSeconds: Double
    /// Of about 10 ms each, for both tracks: some 20 seconds, if the disk stands still.
    @ObservationIgnored private let maximumPieces: Int
    @ObservationIgnored private let create: @Sendable (URL) throws -> any ChunkFile
    @ObservationIgnored private var run = 0
    @ObservationIgnored private var session: Session?
    /// The recording whose files are open, also while they are being closed.
    @ObservationIgnored private var openID: SavedMeeting.ID?
    /// The last look at which the app did not play, in seconds of the recording.
    @ObservationIgnored private var notPlayingAt = 0.0
    /// The last new tap, in the same seconds.
    @ObservationIgnored private var reopenedAt = 0.0
    @ObservationIgnored private var loop: Task<Void, Never>?
    @ObservationIgnored private var work: Task<Void, Never>?
    @ObservationIgnored private var recovery: Task<Void, Never>?

    init(desk: MicrophoneDesk, ports: MeetingPorts, store: MeetingStore, text: FileTranscriptModel, live: PreviewEngine? = nil,
         maximumSeconds: Double = Double(MeetingTesterModel.maximumHours * 3_600),
         maximumPieces: Int = 4_000, create: @escaping @Sendable (URL) throws -> any ChunkFile = { try WaveFile(creating: $0) }) {
        self.desk = desk
        self.ports = ports
        self.store = store
        self.text = text
        preview = MeetingPreview(engine: live, now: ports.now, freeBytes: ports.freeBytes)
        self.maximumSeconds = maximumSeconds
        self.maximumPieces = maximumPieces
        self.create = create
        text.meetingChanged = { [weak self] in self?.save($0) }
        recovery = Task { await recover() }
    }

    /// `usesAppleSpeech`: true while a dictation uses Apple's recognition, which then goes first. `copyText`: how Copy
    /// writes to the clipboard. `live`: the engine of the preview.
    public convenience init(desk: MicrophoneDesk, usesAppleSpeech: @escaping @MainActor () -> Bool = { false },
                            copyText: FileTranscriptModel.CopyText? = nil, live: PreviewEngine? = nil) {
        let text = FileTranscriptModel(copyText: copyText ?? MeetingTesterModel.pasteboard)
        self.init(desk: desk, ports: .live(text: text), store: .live, text: text, live: live)
        follow(usesAppleSpeech)
    }

    private static func pasteboard(_ string: String, _ done: @escaping @MainActor () -> Void) {
        NSPasteboard.general.clearContents()
        if NSPasteboard.general.setString(string, forType: .string) { done() }
    }

    func follow(_ usesApple: @escaping @MainActor () -> Bool) {
        withObservationTracking { text.dictation(usesApple: usesApple()) } onChange: { [weak self] in
            Task { @MainActor in self?.follow(usesApple) }
        }
    }

    /// The microphone is open, or about to be opened or closed.
    public var isRunning: Bool {
        switch phase {
        case .starting, .recording, .stopping: true
        case .idle, .choosing, .confirming: false
        }
    }
    /// The choice of the app or the notice is on the screen.
    public var isBeforeStart: Bool {
        switch phase {
        case .choosing, .confirming: true
        case .idle, .starting, .recording, .stopping: false
        }
    }
    /// The notice and Stop must be seen whole. Until the end of the recording the list is away, and a kept text gives way.
    public var needsRoom: Bool { isBeforeStart || isRunning }
    /// Only while the sound is recorded: its line about a failure says that the recording goes on.
    public var isPreviewShown: Bool {
        if case .recording = phase { preview.isShown } else { false }
    }
    /// Where the sound and the texts of the meetings lie.
    public var folder: URL { store.root }

    // MARK: Record

    /// "Record a Meeting…". Nothing is chosen for the user, and nothing asks macOS for a permission.
    public func choose() {
        guard phase == .idle else { return }
        // Its stop button is in the list, which goes away now.
        stopPlaying()
        message = nil
        phase = .choosing([])
        loop?.cancel()
        loop = Task {
            while !Task.isCancelled, phase != .idle {
                await tick()
                await ports.pause(.seconds(1))
            }
        }
    }

    public func pick(_ app: MeetingApp) {
        guard case .choosing(let apps) = phase, app.isInPerson || apps.contains(app) else { return }
        message = nil
        phase = .confirming(app)
    }

    /// Before a recording only; a running one ends with `stop`.
    public func cancel() {
        switch phase {
        case .choosing, .confirming: phase = .idle
        case .idle, .starting, .recording, .stopping: break
        }
    }

    /// The user read the notice and pressed Start. This is the only way to a recording, and it is good for one.
    public func confirm() {
        guard case .confirming(let app) = phase else { return }
        guard desk.take(.meeting, end: { [weak self] why in self?.asked(why) }) else {
            message = .microphoneBusy
            return
        }
        stopPlaying()
        isTextShown = false
        message = nil
        seconds = 0
        warnings = []
        (notPlayingAt, reopenedAt) = (0, 0)
        run += 1
        phase = .starting(app)
        let id = run
        work = Task { await open(app, id) }
    }

    public func stop() { end(.stopped) }

    /// The desk asks. A meeting goes on when Full is covered or away, and when the user presses the dictation shortcut.
    private func asked(_ why: TesterEnd) {
        switch why {
        case .shortcut, .fullAway: break
        case .fullClosed: end(.fullClosed)
        case .asleep: end(.asleep)
        case .quit:
            stopPlaying()
            end(.quit)
        }
    }

    public func dismissMessage() { message = nil }

    private func open(_ app: MeetingApp, _ id: Int) async {
        await recovery?.value
        let isAllowed = await ports.microphoneIsAllowed()
        guard id == run else { return }
        guard isAllowed else { return refuse(.microphoneMissing) }
        if let free = ports.freeBytes(), free < Self.startBytes { return refuse(.notEnoughSpace) }
        let session: Session
        do { session = try makeSession(app) } catch { return refuse(.cannotSave) }
        self.session = session
        openID = session.directory.lastPathComponent
        let writer = session.writer, limit = maximumPieces
        let copy = preview.begin(start: writer.start, maximumSeconds: maximumSeconds, tracks: tracks(of: app))
        do {
            try await ports.capture.start(app) { [weak self] sound in
                if Self.give(sound, toFiles: { writer.add($0, limit: limit) }, thenPreview: { copy?.add($0, limit: limit) }) { return }
                Task { @MainActor [weak self] in self?.lostPiece(id) }
            }
        } catch {
            if id == run { end(.captureFailed) }
            return
        }
        if id == run { phase = .recording(app) }
    }

    /// The files first, so that nothing of the preview comes before them. The answer is theirs.
    nonisolated static func give(_ sound: TimedSound, toFiles: (TimedSound) -> Bool, thenPreview: (TimedSound) -> Void) -> Bool {
        let isTaken = toFiles(sound)
        thenPreview(sound)
        return isTaken
    }

    /// The writer is too slow by many seconds. A gap that nobody sees is worse than an end.
    private func lostPiece(_ id: Int) {
        if id == run { end(.writeFailed) }
    }

    /// Before anything was opened.
    private func refuse(_ reason: MeetingMessage) {
        desk.giveBack(.meeting)
        phase = .idle
        message = reason
    }

    private func tracks(of app: MeetingApp) -> [MeetingTrack] { app.isInPerson ? [.me] : MeetingTrack.allCases }

    private func makeSession(_ app: MeetingApp) throws -> Session {
        let create = create
        let store = store, directory = try self.store.begin(app: app.name, at: .now, inPerson: app.isInPerson)
        do {
            let writer = try TwoTrackWriter(start: ports.now(), maximumSeconds: maximumSeconds,
                                            tracks: tracks(of: app)) {
                try create(MeetingStore.file($0, in: directory))
            } heard: { tracks in
                try? store.update(directory) { $0.heard = tracks }
            }
            return Session(directory: directory, writer: writer)
        } catch {
            // Just made, and no sound is in it.
            try? store.delete(directory)
            throw error
        }
    }

    /// The files are closed before this returns, so a quit of the app cannot cut them off. The devices close afterwards.
    private func end(_ reason: MeetingEnd) {
        let app: MeetingApp
        switch phase {
        case .starting(let running), .recording(let running): app = running
        case .idle, .choosing, .confirming, .stopping: return
        }
        // The moment that counts; what comes later is cut.
        let now = ports.now()
        run += 1
        phase = .stopping(app)
        let session = session
        self.session = nil
        let result = close(session, app, at: now, reason)
        preview.forget()
        openID = nil
        work = Task {
            await ports.capture.stop()
            desk.giveBack(.meeting)
            message = result
            warnings = []
            await reload()
            phase = .idle
            // The text comes by itself.
            if reason != .quit, let meeting = meetings.first(where: { $0.id == session?.directory.lastPathComponent }) {
                if !isMakingText(ofAnotherThan: meeting) {
                    makeText(meeting)
                } else if self.tracks(in: meeting) != MeetingTracks(you: nil, others: nil) {
                    textNotStarted.insert(meeting.id)
                }
            }
        }
    }

    private func close(_ session: Session?, _ app: MeetingApp, at now: Double, _ reason: MeetingEnd) -> MeetingMessage {
        guard let session else { return .nothingRecorded(reason) }
        let report = session.writer.report(at: now), heard = MeetingTrack.allCases.filter { report.lastHeard[$0] != nil }
        let isClosed = session.writer.finish(at: now)
        // No device gave a single piece, so there is no sound that could be kept.
        if report.lastPiece.isEmpty {
            try? store.delete(session.directory)
            return .nothingRecorded(reason)
        }
        do {
            // The tracks again, because writing them during the recording can have failed. Without an end, the next start
            // of the app repairs the files.
            try store.update(session.directory) {
                $0.heard = heard
                $0.end = isClosed ? reason : nil
            }
        } catch {
            return .notClosed(reason)
        }
        guard isClosed else { return .notClosed(reason) }
        guard !heard.isEmpty else { return .onlySilence(reason) }
        return .saved(reason, missing: tracks(of: app).filter { !heard.contains($0) })
    }

    /// Once a second, from the choice of the app to the end.
    func tick() async {
        switch phase {
        case .choosing:
            let apps = await ports.capture.apps()
            if case .choosing(let old) = phase, old != apps { phase = .choosing(apps) }
        case .recording: await watch()
        case .idle, .confirming, .starting, .stopping: break
        }
    }

    private func watch() async {
        guard let writer = session?.writer else { return }
        let id = run
        preview.look()
        // Not for the space that the preview gives back just now.
        if let free = ports.freeBytes(), free < Self.endBytes, !preview.isFreeingSpace { return end(.lowSpace) }
        let report = writer.report(at: ports.now())
        seconds = report.seconds
        if report.hasFailed { return end(.writeFailed) }
        if report.seconds >= maximumSeconds { return end(.limit) }
        let status = await ports.capture.check()
        guard id == run else { return }
        if !status.appRuns { return end(.appQuit) }
        if let lost = status.lost { return end(lost == .me ? .microphoneLost : .othersLost) }
        // Core Audio may give nothing at all while an app does not play.
        var isInPerson = false
        if case .recording(let app) = phase { isInPerson = app.isInPerson }
        if !status.appPlays { notPlayingAt = report.seconds }
        let missing = report.seconds - max(notPlayingAt, report.lastPiece[.others] ?? 0)
        if missing >= TrackWarning.tapSeconds, report.seconds - reopenedAt >= TrackWarning.tapSeconds {
            reopenedAt = report.seconds
            await ports.capture.reopenOthers()
            guard id == run else { return }
        }
        let found = TrackWarning.all(seconds: report.seconds, lastHeard: report.lastHeard, appPlays: status.appPlays, missing: missing,
                                     hasOthers: !isInPerson)
        if found != warnings { warnings = found }
    }

    // MARK: List

    private func recover() async {
        let (found, error) = await Task.detached { [store] in store.recover() }.value
        if error != nil { message = .listFailed } else if found > 0 { message = .recovered }
        await reload()
    }

    public func reload() async {
        do {
            let all = try await Task.detached { [store] in try store.list() }.value
            meetings = all.filter { $0.id != openID }
            // After the wait, so that a text saved meanwhile counts.
            withText = Set(meetings.map(\.id).filter { store.hasText($0) })
        } catch {
            message = .listFailed
        }
    }

    public func play(_ meeting: SavedMeeting) {
        stopPlaying()
        // The microphone would record it again.
        guard !isRunning, meetings.contains(meeting) else { return }
        do {
            try ports.player.play(meeting.tracks) { [weak self] in self?.playing = nil }
            playing = meeting.id
        } catch {
            message = .playFailed
        }
    }

    public func stopPlaying() {
        ports.player.stop()
        playing = nil
    }

    // MARK: Text

    /// Only one text can be made at a time, and a new one would stop it.
    public var isMakingText: Bool {
        switch text.state {
        case .working, .downloading: textOf != nil
        case .empty, .cancelled, .needsAppleFiles, .done, .failed: false
        }
    }
    public func isMakingText(ofAnotherThan meeting: SavedMeeting) -> Bool { isMakingText && textOf != meeting.id }

    /// The microphone track is the user; the other track is split into speakers. In a meeting in person the microphone
    /// track is split. A track that gave no sound is left out.
    /// A saved text stays until the new one is complete.
    public func makeText(_ meeting: SavedMeeting) {
        guard meetings.contains(meeting), !isMakingText(ofAnotherThan: meeting) else { return }
        let tracks = self.tracks(in: meeting)
        guard tracks.you != nil || tracks.others != nil else { return }
        hold(meeting, isSaved: false)
        ports.makeText(tracks)
    }

    /// The text that is open or being made, or else the saved one. Nothing is recognized.
    public func showText(_ meeting: SavedMeeting) {
        guard meetings.contains(meeting), !isMakingText(ofAnotherThan: meeting) else { return }
        let isOpen = switch text.state {
        case .working, .needsAppleFiles, .downloading, .done: textOf == meeting.id
        case .empty, .cancelled, .failed: false
        }
        if !isOpen, withText.contains(meeting.id) {
            guard let saved = store.text(of: meeting.id) else {
                // Now "Make Text" is offered.
                withText.remove(meeting.id)
                message = .textUnreadable
                return
            }
            hold(meeting, isSaved: true)
            text.showMeeting(saved, of: tracks(in: meeting))
        } else if textOf == meeting.id {
            isTextShown = true
        }
    }

    private func hold(_ meeting: SavedMeeting, isSaved: Bool) {
        textOf = meeting.id
        isTextShown = true
        isTextSaved = isSaved
        textNotStarted.remove(meeting.id)
        if message == .textNotSaved || message == .textUnreadable { message = nil }
    }

    /// The complete text of `textOf`, or a name in it that changed. What is on the screen stays, also when this fails; the
    /// file then has the text from before, or none.
    private func save(_ transcript: FileTranscript) {
        guard let id = textOf else { return }
        do {
            try store.save(transcript, of: id)
            isTextSaved = true
            withText.insert(id)
            if message == .textNotSaved { message = nil }
        } catch {
            isTextSaved = false
            message = .textNotSaved
        }
    }

    private func tracks(in meeting: SavedMeeting) -> MeetingTracks {
        func file(_ track: MeetingTrack) -> URL? {
            guard !meeting.missing.contains(track) else { return nil }
            let name = MeetingStore.file(track, in: meeting.directory).lastPathComponent
            return meeting.tracks.first { $0.lastPathComponent == name }
        }
        return meeting.inPerson ? MeetingTracks(you: nil, others: file(.me))
            : MeetingTracks(you: file(.me), others: file(.others))
    }

    /// After the user's answer to the question, and the text goes with it. Nothing else deletes a recording.
    public func delete(_ meeting: SavedMeeting) async {
        toDelete = nil
        guard meetings.contains(meeting) else { return }
        if playing == meeting.id { stopPlaying() }
        ports.closeText(meeting.directory)
        if textOf == meeting.id {
            // Also when no sound is left, by which the line above knows it.
            text.close()
            (textOf, isTextShown, isTextSaved) = (nil, false, false)
        }
        do { try store.delete(meeting.directory) } catch { message = .deleteFailed }
        await reload()
    }

    /// Returns when all started work is done.
    func settle() async {
        await recovery?.value
        await work?.value
    }
}
