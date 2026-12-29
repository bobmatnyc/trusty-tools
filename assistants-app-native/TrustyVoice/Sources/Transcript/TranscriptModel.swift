import Foundation
import Observation

/// What a running transcript does now, with the part of 1 that is done.
enum TranscriptStep: Equatable, Sendable {
    case joining(Double), words(Double), speakers(Double)
}

/// Why: a transcript takes minutes and only the user may start one, or a download for it.
/// What: one transcript at a time, its progress, and those that are stored. A recording that starts ends it,
/// so that it never takes memory from the recording. Every failure leaves a message.
/// Test: `TranscriptModelTests`
@MainActor @Observable
final class TranscriptModel {
    struct Run: Equatable {
        let id: Recording.ID
        var step = TranscriptStep.joining(0)
        var isCancelling = false
    }
    enum Saved: Equatable { case none, made(Transcript), unreadable }

    private(set) var run: Run?
    /// Nil until it is known.
    private(set) var availability: WordAvailability?
    private(set) var isDownloading = false
    private(set) var notices: [Notice] = []
    /// Only those that `load` was asked for.
    private(set) var saved: [Recording.ID: Saved] = [:]
    /// False until a crashed run is cleaned up.
    private(set) var isReady = false
    /// Whether a new transcript can name speakers.
    var canNameSpeakers: Bool { speakers != nil }

    @ObservationIgnored private let audio: MeetingAudio
    @ObservationIgnored private let words: any WordSource
    @ObservationIgnored private let speakers: (any SpeakerSource)?
    /// Whether a meeting is being recorded.
    @ObservationIgnored var isRecording: @MainActor () -> Bool = { false }
    @ObservationIgnored private var task: Task<Void, Never>?
    /// The recording for which the running transcript has stored its words, which a cancel removes.
    @ObservationIgnored private var draft: Recording?

    init(audio: MeetingAudio, words: any WordSource, speakers: (any SpeakerSource)?) {
        self.audio = audio
        self.words = words
        self.speakers = speakers
    }

    convenience init(locale: Locale = SpeechLanguage.current()) {
        self.init(audio: MeetingAudio(store: MeetingStore()), words: WordSources.current(locale: locale),
                  speakers: SpeakerSources.current())
    }

    /// Once after the start of the app: removes sound that a crashed transcript left.
    func cleanUp() async {
        guard !isReady else { return }
        let error = await Task.detached { [audio] () -> (any Error)? in
            do { try audio.removeLeftovers() } catch { return error }
            return nil
        }.value
        if let error { failed(error, "A temporary copy of a recording could not be removed. The next start of the app tries again.") }
        isReady = true
    }

    func checkAvailability() async { availability = await words.availability() }

    /// Only for a tap that asks for the download. It starts no transcript.
    func download() async {
        guard !isDownloading else { return }
        isDownloading = true
        do { try await words.download() } catch { failed(error, "Apple's speech files were not downloaded.") }
        isDownloading = false
        await checkAvailability()
    }

    func load(_ recording: Recording) {
        do { saved[recording.id] = try TranscriptStore.load(from: recording).map { .made($0) } ?? Saved.none } catch {
            saved[recording.id] = .unreadable
        }
    }

    /// Only for a tap.
    func start(_ recording: Recording) { start(recording, with: nil) }

    /// Only for a tap: adds the labels to a stored transcript that has none, without the word step.
    func addSpeakers(to recording: Recording) {
        guard canNameSpeakers, case .made(let transcript) = saved[recording.id], let words = transcript.unlabelledWords else { return }
        start(recording, with: words)
    }

    private func start(_ recording: Recording, with words: [TimedWord]?) {
        guard run == nil, isReady else { return }
        guard !isRecording() else { notices.append(Notice(MeetingIsRunning())); return }
        run = Run(id: recording.id)
        task = Task { await make(recording, with: words) }
    }

    /// The transcript from before is back when this returns: the engine may go on for a while, and iOS can end the
    /// app in that time. The cancelled run stores nothing any more, because it looks for the cancel on the main actor.
    func cancel() {
        guard run != nil else { return }
        run?.isCancelling = true
        task?.cancel()
        try? removeDraft()
    }

    private func removeDraft() throws {
        guard let recording = draft else { return }
        try TranscriptStore.removeDraft(of: recording)
        draft = nil
        // Not after `forget`.
        if saved[recording.id] != nil { load(recording) }
    }

    /// Before the recording is deleted. From here on nothing is saved for it.
    func forget(_ recording: Recording) {
        if run?.id == recording.id { cancel() }
        saved[recording.id] = nil
    }

    func recordingStarted() {
        guard run != nil, run?.isCancelling == false else { return }
        cancel()
        notices.append(Notice("The transcript was stopped because a recording started. You can start it again later."))
    }

    func dismiss(_ notice: Notice) { notices.removeAll { $0.id == notice.id } }

    private func make(_ recording: Recording, with storedWords: [TimedWord]?) async {
        let (steps, output) = AsyncStream.makeStream(of: TranscriptStep.self, bufferingPolicy: .bufferingNewest(1))
        let watch = Task { for await step in steps { run?.step = step } }
        do {
            // Words that an ended app left are the transcript from before now.
            try TranscriptStore.keepDraft(of: recording)
            let (transcript, speakerError) = try await work(on: recording, with: storedWords) { output.yield($0) }
            // An engine can end like a complete one after a cancel. The save is on the main actor,
            // as `forget` and the delete are, so it never comes between or after them.
            try Task.checkCancellation()
            try TranscriptStore.save(transcript, to: recording)
            draft = nil
            saved[recording.id] = .made(transcript)
            if let speakerError { failed(speakerError, "The speakers could not be told apart, so the transcript has no speaker labels.") }
        } catch {
            // Whatever an engine throws after a cancel is no failure. A cancel leaves everything as it was before.
            if !Task.isCancelled {
                failed(error, draft != nil || storedWords != nil ? "The speaker labels were not added." : "The transcript was not made.")
            } else {
                // Only when `cancel` could not do it. The transcript from before is still on the disk.
                do { try removeDraft() } catch { failed(error, "The transcript from before could not be put back.") }
            }
        }
        output.finish()
        await watch.value
        (run, task, draft) = (nil, nil, nil)
    }

    /// iOS can end the app while the speakers are told apart. Then the next start finds these words.
    private func store(_ transcript: Transcript, for recording: Recording) throws {
        try Task.checkCancellation()
        try TranscriptStore.saveDraft(transcript, to: recording)
        draft = recording
        saved[recording.id] = .made(transcript)
    }

    /// One engine after the other, so that only one is in memory. The words are stored before the speakers start,
    /// and kept when these fail.
    private nonisolated func work(on recording: Recording, with storedWords: [TimedWord]?,
                                  step: @escaping @Sendable (TranscriptStep) -> Void) async throws -> (Transcript, (any Error)?) {
        try await audio.withWholeFile(of: recording, progress: { step(.joining($0)) }) { file, gaps in
            let words: [TimedWord]
            if let storedWords { words = storedWords } else { words = try await self.words.words(in: file) { step(.words($0)) } }
            var unlabelled = Transcript(words: words, segments: nil, gaps: gaps)
            guard let speakers else { return (unlabelled, nil) }
            unlabelled.unlabelledWords = words
            if storedWords == nil { try await store(unlabelled, for: recording) }
            try Task.checkCancellation()
            step(.speakers(0))
            do {
                let segments = try await speakers.segments(in: file) { step(.speakers($0)) }
                return (Transcript(words: words, segments: segments, gaps: gaps), nil)
            } catch { return (unlabelled, error) }
        }
    }

    private func failed(_ error: any Error, _ what: String) {
        notices.append(Notice("\(what) \(error.localizedDescription)"))
    }
}
