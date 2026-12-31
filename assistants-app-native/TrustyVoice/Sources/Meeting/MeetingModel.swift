import Foundation
import Observation

/// Why: the screen must never show a recording that does not happen, and none may end without a word.
/// What: the notice before the first recording, one recording at a time, and the list. "Recording" follows the
/// sound that is in the files, not the microphone. Every end that the user did not ask for leaves a message.
/// Test: `MeetingModelTests`, `MeetingListTests`
@MainActor @Observable
final class MeetingModel {
    enum Phase: Equatable { case idle, starting, recording, noSound, paused, stopping }

    /// Seconds without sound until the screen says so.
    static let quietLimit = 3
    /// Seconds in which nothing reached the files, until the recording ends. It bounds the sound that waits in memory.
    static let stallLimit = 30

    /// The user must confirm the notice before anything is recorded.
    var showsNotice = false
    /// The recording that the user is asked about.
    var toDelete: Recording?
    private(set) var recordings: [Recording] = []
    private(set) var playing: Recording.ID?
    private(set) var seconds = 0.0
    private(set) var notices: [Notice] = []
    let microphone = MicrophoneRun()
    /// Nothing is recorded or deleted while the store closes what a crash left open.
    private(set) var isRecovering = false
    /// The store was looked at once since the app started.
    private(set) var isReady = false
    /// Whether sound arrived and was written in the last seconds. Nil while that is unknown, after each opening.
    private var hasSound: Bool?
    /// Calls of `resume` that are not over. Sound may be written before they return.
    private var resuming = 0

    @ObservationIgnored private let service: any MeetingService
    @ObservationIgnored private let store: MeetingStore
    @ObservationIgnored private let player: any MeetingPlayer
    @ObservationIgnored private let second: Duration
    /// False while any mode uses the microphone.
    @ObservationIgnored var mayPlay: @MainActor () -> Bool = { true }
    @ObservationIgnored private var last = MeetingProgress()
    @ObservationIgnored private var quiet = 0
    @ObservationIgnored private var stalled = 0
    @ObservationIgnored private var pauses = 0
    /// The one message that the recording is still paused. It goes when somebody resumes, or at the end.
    @ObservationIgnored private var pauseNotice: Notice?
    /// Somebody asked for the list while it was being read.
    @ObservationIgnored private var needsReload = false
    @ObservationIgnored private var isListing = false
    /// The recording before the one that was started last.
    @ObservationIgnored private var earlierID: Recording.ID?
    private static let busy = "The recordings are being checked. Try again in a moment."
    @ObservationIgnored private var watch: Task<Void, Never>?

    /// `second` is the time between two looks at the files.
    init(service: any MeetingService, store: MeetingStore, player: any MeetingPlayer, second: Duration = .seconds(1)) {
        self.service = service
        self.store = store
        self.player = player
        self.second = second
    }

    var phase: Phase {
        switch microphone.state {
        case .closed, .uncertain: .idle
        case .opening: .starting
        case .open:
            switch hasSound {
            case nil: .starting
            case true?: .recording
            case false?: .noSound
            }
        case .paused: resuming > 0 ? .starting : .paused
        case .closing: .stopping
        }
    }

    // MARK: Record

    /// Shows the notice instead while it is not confirmed.
    func start() {
        guard !microphone.state.isRunning else { return }
        guard !isRecovering else { notices.append(Notice(Self.busy)); return }
        guard store.isNoticeConfirmed else { showsNotice = true; return }
        notices = []
        seconds = 0
        hasSound = nil
        (last, quiet, stalled) = (MeetingProgress(), 0, 0)
        earlierID = service.recordingID
        microphone.start(open: { [service] in try await service.start() },
                         stop: { [service] in await service.stop() },
                         handle: { [weak self] in self?.handle($0) },
                         failed: { [weak self] in self?.failed($0) })
    }

    /// Without a saved confirmation nothing is recorded.
    func confirmNotice() {
        showsNotice = false
        do { try store.confirmNotice() } catch { failed(error); return }
        start()
    }

    func stop(because cause: String = "Stop was tapped") async { await microphone.stop(because: cause) }

    /// After an interruption. The recording stays paused when the microphone does not come back.
    func resume() async {
        guard microphone.state == .paused else { return }
        let current = pauses
        // The microphone may run again before `service.resume` returns.
        dropPauseNotice()
        resuming += 1
        do {
            try await service.resume()
            resuming -= 1
            // Another interruption can come before this one is over.
            if pauses == current { wentOn() }
        } catch {
            resuming -= 1
            tellPaused("The recording is still paused. Tap Resume to try again. \(error.localizedDescription)")
        }
    }

    /// The user may have opened the app to see why nothing is recorded.
    func becameActive() async {
        tellPaused("The recording did not go on after the interruption. Tap Resume to go on.")
        await reload()
    }

    private func wentOn() {
        microphone.opened()
        dropPauseNotice()
    }

    /// Every message that the recording is paused goes through here, in place of the one before. Says nothing
    /// unless the bar shows "Paused" too.
    private func tellPaused(_ text: String) {
        guard phase == .paused else { return }
        dropPauseNotice()
        let notice = Notice(text)
        pauseNotice = notice
        notices.append(notice)
    }

    private func dropPauseNotice() {
        if let pauseNotice { dismiss(pauseNotice) }
        pauseNotice = nil
    }

    /// Compares what is in the files with a second ago.
    func look() {
        let now = service.progress
        defer { last = now }
        seconds = Double(now.frames) / Double(WaveFile.sampleRate)
        guard microphone.state == .open else {
            (quiet, stalled) = (0, 0)
            return
        }
        quiet = now.soundParts == last.soundParts ? quiet + 1 : 0
        stalled = now.frames == last.frames ? stalled + 1 : 0
        if quiet == 0 { hasSound = true } else if quiet >= Self.quietLimit { hasSound = false }
        guard stalled >= Self.stallLimit else { return }
        notices.append(Notice("The recording ended because no sound was saved for \(Self.stallLimit) seconds. What was saved before is kept."))
        Task { await stop(because: "no sound was saved for \(Self.stallLimit) s") }
    }

    private func handle(_ event: MeetingEvent) {
        switch event {
        case .opened:
            microphone.opened()
            watch = Task { [weak self, second] in
                while !Task.isCancelled {
                    try? await Task.sleep(for: second)
                    guard !Task.isCancelled, let self else { return }
                    self.look()
                }
            }
        case .paused:
            pauses += 1
            hasSound = nil
            // Sound from before the pause says nothing about the time after it.
            (last, quiet) = (service.progress, 0)
            microphone.paused()
        case .resumed:
            wentOn()
        case .soundSaved:
            hasSound = true
            quiet = 0
        case .interruptionEnded(let shouldResume):
            guard microphone.state == .paused else { return }
            if shouldResume {
                Task { await resume() }
            } else {
                tellPaused("The interruption is over, but the recording is still paused. Tap Resume to go on.")
            }
        case .deviceLost:
            notices.append(Notice("An audio device was disconnected. The recording goes on if another microphone is there."))
        case .ended(let outcome):
            watch?.cancel()
            dropPauseNotice()
            seconds = Double(service.progress.frames) / Double(WaveFile.sampleRate)
            if let error = outcome.error {
                failed(error)
            } else if !outcome.hasSound {
                notices.append(Notice("Nothing was recorded, because no sound arrived."))
            } else if !outcome.isComplete {
                notices.append(Notice("The last second of the recording may be missing."))
            }
            if let error = outcome.releaseError { failed(error) }
            microphone.closed(isReleased: outcome.releaseError == nil, cause: outcome.error)
            Task { await reload() }
        }
    }

    // MARK: List

    /// Closes what a crash left open, unless something is being recorded now, and reads the list again.
    /// The disk is read and written off the main actor.
    func reload() async {
        guard !isRecovering, !isListing else { needsReload = true; return }
        repeat {
            needsReload = false
            await readStore()
        } while needsReload
    }

    private func readStore() async {
        isListing = true
        defer { isListing = false }
        if !microphone.state.isRunning {
            isRecovering = true
            let (closed, error) = await Task.detached { [store] in store.recover() }.value
            isRecovering = false
            isReady = true
            if closed > 0 {
                notices.append(Notice("A recording that was not finished was found and saved. Its last seconds may be missing."))
            }
            if let error { failed(error, "An unfinished recording could not be closed.") }
        }
        do {
            let all = try await Task.detached { [store] in try store.list() }.value
            // The running one is not complete yet.
            let id = service.recordingID
            // Until the new one has its id, the service still names the one before it.
            let running = microphone.state.isRunning && id != earlierID ? id : nil
            recordings = all.filter { $0.id != running }
        } catch {
            failed(error, "The recordings could not be listed.")
        }
    }

    func play(_ recording: Recording) {
        stopPlaying()
        guard mayPlay() else {
            notices.append(Notice("Stop the microphone before you play a recording."))
            return
        }
        do {
            try player.play(recording.chunks) { [weak self] error in
                self?.playing = nil
                if let error { self?.failed(error, "The recording stopped playing.") }
            }
            playing = recording.id
        } catch { failed(error, "The recording could not be played.") }
    }

    func stopPlaying() {
        player.stop()
        playing = nil
    }

    /// Deletes the recording that the user was asked about.
    func delete(_ recording: Recording) async {
        toDelete = nil
        guard !isRecovering else { notices.append(Notice(Self.busy)); return }
        if playing == recording.id { stopPlaying() }
        do { try store.delete(recording) } catch {
            failed(error, "The recording was not deleted, or not completely. Its files may still be on this device.")
        }
        await reload()
    }

    func dismiss(_ notice: Notice) { notices.removeAll { $0.id == notice.id } }

    private func failed(_ error: any Error) { notices.append(Notice(error)) }

    private func failed(_ error: any Error, _ what: String) {
        notices.append(Notice("\(what) \(error.localizedDescription)"))
    }
}
