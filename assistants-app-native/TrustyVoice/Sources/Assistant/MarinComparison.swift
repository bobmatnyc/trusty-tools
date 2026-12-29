import AVFAudio
import Foundation
import Observation
import os

/// Why: only the ear can judge the settings, and a trial must not become a turn of the conversation.
/// What: one fixed phrase in the Marin voice, first as today and then with the user's settings. Both sounds are loaded
/// before the first one plays. It uses the voice request only: no turn, no history, no microphone and no other voice.
/// It ends with `stop`, which also closes the request and deletes the sounds.
/// Test: `MarinComparisonTests`
@MainActor @Observable
final class MarinComparison {
    enum Part: Int, CaseIterable {
        case today, yours
        var title: String { self == .today ? "As today" : "Your settings" }
    }
    enum Step: Equatable { case idle, loading, playing(Part) }
    typealias Speak = @Sendable (String, MarinControls, @escaping MarinClient.Receive) async throws -> Void

    /// Fixed, so that no text of the user is sent again for a trial.
    nonisolated static let phrase = "Good morning. Your first meeting is at half past nine, and it takes about an hour. "
        + "After that, the afternoon is free. Shall I read you the notes?"
    nonisolated static let sampleRate = 24_000.0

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

    init(speak: @escaping Speak = { _, _, _ in throw MarinProblem.notConnected }, player: (any MeetingPlayer)? = nil) {
        self.speak = speak
        self.player = player ?? FilePlayer()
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
                    files.append(try Self.file(sound))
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
        files.forEach { try? FileManager.default.removeItem(at: $0) }
        files = []
        step = .idle
    }

    private func load(_ controls: MarinControls) async throws -> [Float] {
        let sound = OSAllocatedUnfairLock(initialState: [Float]())
        do { try await speak(Self.phrase, controls) { new in sound.withLock { $0 += new } } } catch {
            // The app closed the request itself, for example by a lock.
            if error is CancellationError { throw error }
            throw MarinProblem(error)
        }
        let samples = sound.withLock { $0 }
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
    private static func file(_ samples: [Float]) throws -> URL {
        guard let format = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: 1),
              let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(samples.count)),
              let channel = buffer.floatChannelData?[0] else { throw MarinProblem.broken }
        for (index, sample) in samples.enumerated() { channel[index] = sample }
        buffer.frameLength = buffer.frameCapacity
        let url = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString + ".caf")
        try AVAudioFile(forWriting: url, settings: format.settings).write(from: buffer)
        return url
    }
}
