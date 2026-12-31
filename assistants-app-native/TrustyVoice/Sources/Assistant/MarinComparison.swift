import AVFAudio
import Foundation
import Observation
import os

/// Why: only the ear can judge the settings, and a trial must not become a turn of the conversation.
/// What: one fixed phrase in the Marin voice, first as today and then with the user's settings. Both sounds are loaded
/// before the first one plays. It uses the voice request only: no turn, no history, no microphone and no other voice.
/// It ends with `stop`, which also closes the request and deletes the sounds. What a crash left is deleted at the next start of the app.
/// Test: `MarinComparisonTests`
@MainActor @Observable
final class MarinComparison {
    enum Part: Int, CaseIterable {
        case today, yours
        var title: String { self == .today ? "As today" : "Your settings" }
    }
    enum Step: Equatable { case idle, loading, playing(Part) }
    typealias Speak = @Sendable (String, MarinControls, @escaping MarinClient.Allowed, @escaping MarinClient.Receive) async throws -> Void

    /// Fixed, so that no text of the user is sent again for a trial.
    nonisolated static let phrase = "Good morning. Your first meeting is at half past nine, and it takes about an hour. "
        + "After that, the afternoon is free. Shall I read you the notes?"
    nonisolated static let sampleRate = 24_000.0
    /// Samples of one sound: 60 s. The phrase takes about 10 s.
    nonisolated static let limit = 60 * 24_000

    private(set) var step = Step.idle
    /// Why the last trial did not play to its end.
    private(set) var problem: String?
    /// The user's yes to Marin is there, and no microphone is open.
    @ObservationIgnored var isAllowed: @MainActor () -> Bool = { false }
    /// Stops what else the app plays.
    @ObservationIgnored var beforePlaying: @MainActor () -> Void = {}
    @ObservationIgnored private let speak: Speak
    @ObservationIgnored private let player: any MeetingPlayer
    @ObservationIgnored private var work: Task<Void, Never>?
    @ObservationIgnored private var files: [URL] = []
    /// Holds nothing but the sounds of this comparison.
    @ObservationIgnored private let folder: URL
    @ObservationIgnored private let write: @MainActor (AVAudioPCMBuffer, URL) throws -> Void

    init(speak: @escaping Speak = { _, _, _, _ in throw MarinProblem.notConnected }, player: (any MeetingPlayer)? = nil,
         folder: URL = .temporaryDirectory.appending(path: "marin-comparison", directoryHint: .isDirectory),
         write: @escaping @MainActor (AVAudioPCMBuffer, URL) throws -> Void = {
             try AVAudioFile(forWriting: $1, settings: $0.format.settings).write(from: $0)
         }) {
        self.speak = speak
        self.player = player ?? FilePlayer()
        self.folder = folder
        self.write = write
        clear()
    }

    private func clear() {
        try? FileManager.default.removeItem(at: folder)
    }

    /// `controls` must be what the Mac gets, so already `limited`.
    func start(_ controls: MarinControls) {
        guard step == .idle, controls != .today, isAllowed() else { return }
        problem = nil
        step = .loading
        work = Task { [earlier = work] in
            // One request at a time: the Mac has two places for all devices.
            await earlier?.value
            do {
                for controls in [.today, controls] {
                    try Task.checkCancellation()
                    guard isAllowed() else { return stop() }
                    let sound = try await load(controls)
                    try Task.checkCancellation()
                    files.append(try file(sound))
                }
                guard isAllowed() else { return stop() }
                beforePlaying()
                play(.today)
            } catch {
                // After a stop there is nothing to say, and a new trial may have begun.
                guard !Task.isCancelled else { return }
                end(error)
            }
        }
    }

    func stop() {
        work?.cancel()
        player.stop()
        clear()
        files = []
        step = .idle
    }

    private func load(_ controls: MarinControls) async throws -> [Float] {
        struct Sound { var samples: [Float] = []; var isTooLong = false }
        let sound = OSAllocatedUnfairLock(initialState: Sound())
        let isStillAllowed: MarinClient.Allowed = { @MainActor [weak self] in self?.isAllowed() ?? false }
        let request = Task { [speak] in
            try await speak(Self.phrase, controls, isStillAllowed) { new in
                let isTooLong = sound.withLock { sound in
                    if sound.samples.count + new.count > Self.limit { sound.isTooLong = true }
                    if !sound.isTooLong { sound.samples += new }
                    return sound.isTooLong
                }
                // The sound arrives in the task of the request, so this closes the request.
                if isTooLong { withUnsafeCurrentTask { (task) -> Void in task?.cancel() } }
            }
        }
        let result = await withTaskCancellationHandler { await request.result } onCancel: { request.cancel() }
        guard !sound.withLock({ $0.isTooLong }) else { throw MarinProblem.broken }
        do { try result.get() } catch {
            // The app closed the request itself, for example by a lock.
            if error is CancellationError { throw error }
            throw MarinProblem(error)
        }
        let samples = sound.withLock { $0.samples }
        guard !samples.isEmpty else { throw MarinProblem.broken }
        return samples
    }

    private func play(_ part: Part) {
        step = .playing(part)
        do {
            try player.play([files[part.rawValue]]) { [weak self] error in
                guard let self, self.step == .playing(part) else { return }
                if let error { end(error) } else if part == .today { play(.yours) } else { stop() }
            }
        } catch { end(error) }
    }

    private func end(_ error: any Error) {
        stop()
        problem = switch error {
        case is CancellationError: nil
        case MarinProblem.sessionEnded: "The session with your Mac has ended. Unlock it, then compare again."
        default: error.localizedDescription
        }
    }

    /// `FilePlayer` plays files.
    private func file(_ samples: [Float]) throws -> URL {
        guard let format = AVAudioFormat(standardFormatWithSampleRate: Self.sampleRate, channels: 1),
              let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(samples.count)),
              let channel = buffer.floatChannelData?[0] else { throw MarinProblem.broken }
        for (index, sample) in samples.enumerated() { channel[index] = sample }
        buffer.frameLength = buffer.frameCapacity
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let url = folder.appending(path: UUID().uuidString + ".caf")
        try write(buffer, url)
        return url
    }
}
