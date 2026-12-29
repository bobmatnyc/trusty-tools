import Foundation
import Observation

public enum FileStep: Equatable, Sendable {
    case reading(Double)
    /// Dictation uses Apple's recognition now.
    case waiting
    case words(Double), speakers(Double)
}

public enum FileState: Equatable, Sendable {
    case empty, cancelled
    case working(FileStep)
    /// Apple's speech files are missing; only a click downloads them.
    case needsAppleFiles, downloading
    case done(FileTranscript)
    case failed(FileProblem)
}

/// Why: the user opens a recording that they have already, and sees who said what. This records nothing.
/// What: one file at a time: a temporary copy, the words from Apple, then the speakers. Only the copy is on the disk,
/// until the run ends or the user cancels. `run` changes with each start and cancel; a piece of an older run changes
/// nothing. A dictation with Apple's engine goes first: the word step stops and begins again afterwards.
/// Test: `FileTranscriptModelTests`
@MainActor @Observable public final class FileTranscriptModel {
    public enum Copied: Equatable, Sendable { case all, turn(Int) }
    /// Puts text on the clipboard, and calls back once it is there.
    public typealias CopyText = @MainActor (String, @escaping @MainActor () -> Void) -> Void

    public private(set) var state = FileState.empty
    public private(set) var file: URL?
    public private(set) var copied: Copied?
    /// The turn whose label is a text field now.
    public private(set) var namingTurn: Int?
    /// What is in that field.
    public var typedName = ""
    /// The same file ran again, so its names from before are gone.
    public private(set) var hasClearedNames = false

    /// Gets the text of a recorded meeting when it is complete, and never the text of an opened file.
    @ObservationIgnored public var meetingFinished: (@MainActor (FileTranscript) -> Void)?
    @ObservationIgnored private let sound: SoundCopy
    @ObservationIgnored let words: any WordSource
    @ObservationIgnored let speakers: any SpeakerSource
    @ObservationIgnored private let copyText: CopyText
    @ObservationIgnored private var run = 0
    /// Set when `file` is a track of a recorded meeting.
    @ObservationIgnored private var meeting: MeetingTracks?
    @ObservationIgnored private var work: Task<Void, Never>?
    @ObservationIgnored private var downloadWork: Task<Void, Never>?
    @ObservationIgnored private var temporary: URL?
    @ObservationIgnored private var dictationUsesApple = false
    @ObservationIgnored private var wordWork: Task<[TimedWord], any Error>?
    @ObservationIgnored private var waiter: CheckedContinuation<Void, Never>?

    init(sound: SoundCopy, words: any WordSource, speakers: any SpeakerSource, copyText: @escaping CopyText) {
        self.sound = sound
        self.words = words
        self.speakers = speakers
        self.copyText = copyText
        // What a crash left.
        sound.removeAll()
    }

    /// The language is the one of dictation.
    public convenience init(copyText: @escaping CopyText) {
        self.init(sound: .live, words: AppleWordSource(locale: .current), speakers: FluidSpeakerSource(), copyText: copyText)
    }

    // MARK: What the user does

    public func open(_ url: URL) {
        // The numbers of a new run can belong to other voices, so no name goes over to it.
        if url != file {
            hasClearedNames = false
        } else if case .done(let transcript) = state, transcript.hasNames {
            hasClearedNames = true
        }
        stop()
        meeting = nil
        file = url
        begin(url)
    }

    /// The tracks of a recorded meeting. They are read where they lie, and nothing is written.
    public func openMeeting(_ tracks: MeetingTracks) {
        guard let first = tracks.others ?? tracks.you else { return }
        // As in `open`: no name goes over to another run.
        if first != file { hasClearedNames = false } else if case .done(let old) = state, old.hasNames { hasClearedNames = true }
        stop()
        meeting = tracks
        file = first
        begin(first)
    }

    /// The saved text of a recorded meeting. Nothing is recognized.
    public func showMeeting(_ transcript: FileTranscript, of tracks: MeetingTracks) {
        stop()
        meeting = tracks
        file = tracks.others ?? tracks.you
        hasClearedNames = false
        state = .done(transcript)
    }

    /// Returns at once: an engine that still computes has no say any more.
    public func cancel() {
        switch state {
        case .working, .downloading, .needsAppleFiles: break
        case .empty, .cancelled, .done, .failed: return
        }
        stop()
        state = .cancelled
    }

    public func again() {
        switch state {
        case .cancelled, .failed:
            guard let file else { return }
            stop()
            begin(file)
        case .empty, .working, .needsAppleFiles, .downloading, .done: break
        }
    }

    /// The window closes, and the transcript is gone from the memory.
    public func close() {
        stop()
        meeting = nil
        file = nil
        hasClearedNames = false
        state = .empty
    }

    public func quit() {
        close()
        sound.removeAll()
    }

    /// Only for a click that asks for exactly this. The file goes on afterwards.
    public func download() {
        guard state == .needsAppleFiles, let file else { return }
        stop()
        let id = run
        state = .downloading
        downloadWork = Task { [words] in
            do {
                try await words.download()
                if id == run { begin(file) }
            } catch {
                if id == run { state = .failed(.downloadFailed) }
            }
        }
    }

    /// A click on the label. Text in another open field is dropped, as with Esc.
    public func startNaming(_ turn: SpokenTurn) {
        guard case .done(let transcript) = state, turn.speaker != nil, transcript.turns.contains(turn) else { return }
        typedName = turn.name ?? ""
        namingTurn = turn.id
    }

    /// Return in the field.
    public func saveName() {
        guard let id = namingTurn, case .done(var transcript) = state,
              let speaker = transcript.turns.first(where: { $0.id == id })?.speaker else { return }
        transcript.rename(speaker, to: typedName)
        cancelNaming()
        copied = nil
        hasClearedNames = false
        state = .done(transcript)
    }

    /// Another number after each new run, start or end of a text. Work for one text must not reach another one.
    public var textNumber: Int { run }

    /// The sound whose speakers were told apart. Nil for an opened file.
    public var voiceTrack: URL? { meeting?.others }

    /// A name that the user agreed to with a click, for a speaker without one.
    public func setName(_ speaker: Int, _ name: String) {
        guard case .done(var transcript) = state,
              transcript.turns.contains(where: { $0.speaker == speaker && $0.name == nil }) else { return }
        transcript.rename(speaker, to: name)
        copied = nil
        state = .done(transcript)
    }

    /// The person was deleted: every speaker with this name has the number again.
    public func removeName(_ name: String) {
        cancelNaming()
        guard case .done(var transcript) = state else { return }
        for speaker in Set(transcript.turns.filter { $0.name?.lowercased() == name.lowercased() }.compactMap(\.speaker)) {
            transcript.rename(speaker, to: "")
        }
        copied = nil
        state = .done(transcript)
    }

    /// Esc in the field.
    public func cancelNaming() {
        namingTurn = nil
        typedName = ""
    }

    public func copyAll() {
        guard case .done(let transcript) = state else { return }
        copy(transcript.copyText, as: .all)
    }

    public func copy(_ turn: SpokenTurn) {
        guard case .done(let transcript) = state, transcript.turns.contains(turn) else { return }
        copy(turn.copyText, as: .turn(turn.id))
    }

    private func copy(_ text: String, as what: Copied) {
        copied = nil
        let id = run
        copyText(text) { [weak self] in if self?.run == id { self?.copied = what } }
    }

    /// Dictation tells when it starts and stops to use Apple's recognition. It never waits for a file.
    public func dictation(usesApple: Bool) {
        guard usesApple != dictationUsesApple else { return }
        dictationUsesApple = usesApple
        if usesApple { wordWork?.cancel() } else { wake() }
    }

    // MARK: One run

    private func stop() {
        run += 1
        work?.cancel()
        downloadWork?.cancel()
        wordWork?.cancel()
        wake()
        if let temporary { sound.remove(temporary) }
        temporary = nil
        copied = nil
        cancelNaming()
    }

    private func wake() {
        waiter?.resume()
        waiter = nil
    }

    private func begin(_ url: URL) {
        run += 1
        let id = run, earlier = work
        state = .working(.reading(0))
        work = Task(priority: .utility) {
            // A cancelled engine may still compute; two at once would need twice the memory.
            await earlier?.value
            guard id == run else { return }
            do {
                let transcript: FileTranscript
                if let meeting { transcript = try await transcribe(meeting, id) } else { transcript = try await transcribe(url, id) }
                guard id == run else { return }
                state = .done(transcript)
                if meeting != nil { meetingFinished?(transcript) }
            } catch {
                guard id == run else { return }
                state = error as? TranscriptError == .notInstalled ? .needsAppleFiles : .failed(FileProblem(error))
            }
        }
    }

    private func transcribe(_ url: URL, _ id: Int) async throws -> FileTranscript {
        switch await words.availability() {
        case .ready: break
        case .needsDownload, .downloading: throw TranscriptError.notInstalled
        case .unavailable(let reason): throw FileProblem.unsupported(reason)
        }
        try check(id)
        let copy = sound.newFile()
        temporary = copy
        // Also when `stop` came before the copy was there.
        defer { sound.remove(copy) }
        var seconds = StepSeconds()
        let clock = ContinuousClock()
        var start = clock.now
        func took() -> Double {
            defer { start = clock.now }
            return start.duration(to: clock.now) / .seconds(1)
        }
        let copied = try await Self.make(sound, url, copy) { [weak self] part in self?.show(.reading(part), id) }
        try check(id)
        seconds.reading = took()
        let heard = try await wordsAfterDictation(in: copy, id)
        try check(id)
        seconds.words = took()
        guard heard.contains(where: { !$0.text.allSatisfy(\.isWhitespace) }) else {
            throw copied.endsEarly ? FileProblem.noSpeechBeforeEarlyEnd(copied.seconds) : .noSpeech
        }
        show(.speakers(0), id)
        var segments: [SpeakerSegment]?
        do {
            segments = try await speakers.segments(in: copy, progress: report(id) { .speakers($0) })
        } catch {
            // The text is still useful; the window says that the labels are missing.
            segments = nil
        }
        try check(id)
        seconds.speakers = took()
        var transcript = FileTranscript(words: heard, segments: segments)
        transcript.seconds = seconds
        if copied.endsEarly { transcript.endsEarlyAt = copied.seconds }
        return transcript
    }

    func check(_ id: Int) throws {
        if id != run { throw CancellationError() }
    }

    /// Off the main actor.
    @concurrent private nonisolated static func make(_ sound: SoundCopy, _ original: URL, _ copy: URL,
                                                     progress: @escaping @MainActor (Double) -> Void) async throws -> CopiedSound {
        try await sound.make(of: original, at: copy) { part in Task { @MainActor in progress(part) } }
    }

    /// Ends when the words are complete, however often a dictation came between.
    /// `from` and `share`: the part of the word step that this sound is.
    func wordsAfterDictation(in copy: URL, _ id: Int, from: Double = 0, share: Double = 1) async throws -> [TimedWord] {
        while true {
            while dictationUsesApple {
                show(.waiting, id)
                await withCheckedContinuation { waiter = $0 }
                try check(id)
            }
            show(.words(0), id)
            let report = report(id) { .words(from + $0 * share) }
            let task = Task(priority: .utility) { [words] in try await words.words(in: copy, progress: report) }
            wordWork = task
            let result = await task.result
            wordWork = nil
            try check(id)
            // Only a dictation cancels it in a run that goes on.
            if task.isCancelled, case .failure = result { continue }
            return try result.get()
        }
    }

    func report(_ id: Int, _ step: @escaping @Sendable (Double) -> FileStep) -> @Sendable (Double) -> Void {
        { [weak self] part in Task { @MainActor in self?.show(step(part), id) } }
    }

    /// Reports can arrive late and in another order, so within a step the part only grows.
    func show(_ step: FileStep, _ id: Int) {
        guard id == run, case .working(let old) = state else { return }
        switch (old, step) {
        case (.reading(let before), .reading(let now)) where now > before: break
        case (.words(let before), .words(let now)) where now > before: break
        case (.speakers(let before), .speakers(let now)) where now > before: break
        case (.reading, .waiting), (.reading, .words(0)), (.words, .waiting), (.waiting, .words(0)), (.words, .speakers(0)): break
        default: return
        }
        state = .working(step)
    }
}
