import CryptoKit
import Foundation
import NamedVoices
@testable import FileTranscript
@testable import MeetingTester

// Made-up words, turns and number lists. No sound and no voice of a person is used.

private struct MadeWords: WordSource {
    func availability() async -> WordAvailability { .ready }
    func download() async throws {}
    func words(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [TimedWord] {
        guard file.lastPathComponent == "others.wav" else { return [] }
        return [TimedWord(text: " one", start: 1, end: 2), TimedWord(text: " two", start: 76, end: 77),
                TimedWord(text: " three", start: 156, end: 157)]
    }
}

/// Speaker 1 speaks 70 s, speaker 2 75 s, speaker 3 30 s.
private struct MadeSpeakers: SpeakerSource {
    func segments(in file: URL, progress: @escaping @Sendable (Double) -> Void) async throws -> [SpeakerSegment] {
        [SpeakerSegment(speaker: "b", start: 0, end: 70), SpeakerSegment(speaker: "a", start: 75, end: 150),
         SpeakerSegment(speaker: "c", start: 155, end: 185)]
    }
}

struct ModelFailed: Error {}

/// Gives each piece the list of the speaker in whose time it starts.
final class FakeEmbedder: VoiceEmbedder, @unchecked Sendable {
    var mark: String? = "m1"
    /// The model itself fails.
    var fails = false
    var lists: [[Float]] = [[1, 0, 0], [0, 1, 0], [0, 0, 1]]
    private(set) var calls: [[ClosedRange<Double>]] = []
    /// Runs while the numbers are made.
    var during: (@MainActor @Sendable () -> Void)?

    func vectors(in file: URL, pieces: [ClosedRange<Double>]) async throws -> [[Float]] {
        calls.append(pieces)
        await during?()
        if fails { throw ModelFailed() }
        return pieces.map { lists[$0.lowerBound < 75 ? 0 : $0.lowerBound < 155 ? 1 : 2] }
    }
}

final class TesterKeys: VoiceKeys, @unchecked Sendable {
    struct Refused: Error {}
    var keys: [String: SymmetricKey] = [:]
    var refuses = false
    /// Every call, as the Keychain would be asked.
    private(set) var touched = 0

    func key(_ id: String) throws -> SymmetricKey {
        touched += 1
        guard !refuses, let key = keys[id] else { throw Refused() }
        return key
    }
    func makeKey() throws -> (id: String, key: SymmetricKey) {
        touched += 1
        guard !refuses else { throw Refused() }
        let id = UUID().uuidString, key = SymmetricKey(size: .bits256)
        keys[id] = key
        return (id, key)
    }
    func destroy(_ id: String) throws {
        touched += 1
        keys[id] = nil
    }
    func ids() throws -> [String] {
        touched += 1
        return Array(keys.keys)
    }
    func destroyAll() throws {
        touched += 1
        keys = [:]
    }
}

/// The text of one made-up meeting, with a voice store of its own.
@MainActor final class VoiceRig {
    static let day = Date(timeIntervalSince1970: 1_798_500_000)
    let folder = URL.temporaryDirectory.appending(path: "named-\(UUID().uuidString)", directoryHint: .isDirectory)
    let keys = TesterKeys(), embedder = FakeEmbedder()
    let text: FileTranscriptModel
    let store: VoiceStore
    let voices: MeetingVoices

    init(stored: [StoredVoice] = []) async throws {
        text = FileTranscriptModel(sound: SoundCopy(directory: folder.appending(path: "copies", directoryHint: .isDirectory)),
                                   words: MadeWords(), speakers: MadeSpeakers()) { _, done in done() }
        store = VoiceStore(directory: folder.appending(path: "Voices", directoryHint: .isDirectory), keys: keys)
        try store.write(stored)
        voices = MeetingVoices(text: text, store: store, embedder: embedder, now: { VoiceRig.day })
        await open()
    }
    deinit { try? FileManager.default.removeItem(at: folder) }

    /// A new run of the text; it is not ready at once.
    func startOpening() {
        text.openMeeting(MeetingTracks(you: folder.appending(path: "me.wav"), others: folder.appending(path: "others.wav")))
    }

    func open() async {
        startOpening()
        await waitForText()
    }

    func waitForText() async {
        for _ in 0..<5_000 where transcript == nil { try? await Task.sleep(for: .milliseconds(1)) }
    }

    var transcript: FileTranscript? { if case .done(let transcript) = text.state { transcript } else { nil } }
    var labels: [String] { transcript?.turns.map(\.label) ?? [] }
    var saved: [StoredVoice] { (try? store.read()) ?? [] }

    func name(_ speaker: Int, _ name: String) {
        guard let turn = transcript?.turns.first(where: { $0.speaker == speaker }) else { return }
        text.startNaming(turn)
        text.typedName = name
        text.saveName()
    }

    /// The tick and the answer to its question.
    func remember(_ speaker: Int) async {
        voices.askToRemember(speaker)
        if let question = voices.question { await voices.remember(question) }
    }
}

func person(_ name: String, _ numbers: [Float], mark: String = "m1") -> StoredVoice {
    StoredVoice(name: name, numbers: numbers, mark: mark, dates: [Date(timeIntervalSince1970: 1_000)])
}
