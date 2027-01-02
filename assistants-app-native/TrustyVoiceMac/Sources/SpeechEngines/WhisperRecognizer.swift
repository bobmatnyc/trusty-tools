import Foundation
import VoiceMacCore
import WhisperKit

/// Why: the user compares Whisper with Apple and Parakeet.
/// What: loads the checked folder with WhisperKit. The tokenizer is set before the models load, because
/// WhisperKit's own loader fetches one from the network when the local one fails. WhisperKit writes no log.
/// One silent second runs through the model before it counts as loaded, so an error shows before the user speaks.
/// Test: scripts/remote-model-test.sh with the real model; `FakeRecognizer` stands in for it in tests.
public actor WhisperRecognizer: PartRecognizer {
    enum Failure: Error { case notLoaded, language }

    /// WhisperKit fills each sound up to 30 seconds itself.
    public nonisolated let minimumSamples = 0
    private let language: String?
    private let heard: (@Sendable ([Int], [SpokenPart]) -> Void)?
    private var kit: WhisperKit?

    /// `language` is a code of Whisper; without one nothing loads. `heard` gets all edges and parts, for engine-check only.
    public init(language: String?, heard: (@Sendable ([Int], [SpokenPart]) -> Void)? = nil) {
        self.language = language
        self.heard = heard
    }

    public func load(from folder: URL) async throws {
        let tokenizer = try await LocalTokenizer(folder: folder.appending(path: WhisperModel.tokenizerFolder,
                                                                          directoryHint: .isDirectory))
        // WhisperKit would write English for a language that the tokenizer does not know.
        guard let language, tokenizer.knows(language: language) else { throw Failure.language }
        let kit = try await WhisperKit(WhisperKitConfig(modelFolder: folder.path(percentEncoded: false), verbose: false,
                                                        logLevel: .none, prewarm: false, load: false, download: false))
        kit.tokenizer = tokenizer
        // WhisperKit sets this only together with its own tokenizer.
        kit.textDecoder.isModelMultilingual = true
        try await kit.loadModels()
        _ = try await parts(of: [Float](repeating: 0, count: 16_000), edges: [], with: kit, language: language)
        self.kit = kit
    }

    /// Lets go of the models. A recognition that still computes after a cancel keeps them until it ends;
    /// `unloadModels` would take them away under it.
    public func unload() async { kit = nil }

    public func parts(of samples: [Float], edges: [Int]) async throws -> [SpokenPart] {
        guard let kit, let language else { throw Failure.notLoaded }
        let found = try await parts(of: samples, edges: edges, with: kit, language: language)
        heard?(edges, found)
        return found
    }

    /// The limits against invented text are WhisperKit's own: no-speech probability 0.6, mean log
    /// probability -1.0, compression 2.4. No chunking: WhisperKit only logs an error in a chunk, and the
    /// words of that chunk would be missing. WhisperKit reads clips as start, end, start, end and so on; the
    /// last one runs to the end of the sound. Its times count from the start of the whole sound.
    private func parts(of samples: [Float], edges: [Int], with kit: WhisperKit, language: String) async throws -> [SpokenPart] {
        let times = edges.map { Float(Double($0) / 16_000) }
        let clips: [Float] = times.isEmpty ? [] : [0] + times.flatMap { [$0, $0] }
        let options = DecodingOptions(task: .transcribe, language: language, usePrefillPrompt: true, detectLanguage: false,
                                      skipSpecialTokens: true, clipTimestamps: clips,
                                      chunkingStrategy: ChunkingStrategy.none)
        let results: [TranscriptionResult] = try await kit.transcribe(audioArray: samples, decodeOptions: options)
        return results.flatMap(\.segments).map { segment in
            SpokenPart(segment.text, from: Double(segment.start), to: Double(segment.end), window: Self.numbers(of: segment))
        }
    }

    /// WhisperKit copies the numbers of a window into each of its segments. A no-speech probability of exactly 0 is the value it
    /// starts with, before it reads one, and what it gives when it cannot; so here 0 means missing.
    private static func numbers(of segment: TranscriptionSegment) -> WindowNumbers {
        WindowNumbers(noSpeech: segment.noSpeechProb == 0 ? nil : segment.noSpeechProb, meanLogProbability: segment.avgLogprob,
                      compression: segment.compressionRatio, temperature: segment.temperature)
    }
}

/// The tokenizer from checked files only. Each special token must be there; WhisperKit's own class, which
/// cannot be made from outside, would take a default number instead.
private struct LocalTokenizer: WhisperTokenizer {
    enum Failure: Error { case missing(String) }

    private let base: TokenizerWrapper
    let specialTokens: SpecialTokens
    let allLanguageTokens: Set<Int>

    init(folder: URL) async throws {
        // Reads the folder only. The hub object is a required part; it gets no token and no real address.
        let hub = HubApiWrapper(downloadBase: folder, hfToken: "", endpoint: "https://unused.invalid")
        let base = try await AutoTokenizerWrapper.from(modelFolder: folder, hubApi: hub)
        func id(_ name: String) throws -> Int {
            guard let id = Self.id(name, base) else { throw Failure.missing(name) }
            return id
        }
        self.base = base
        specialTokens = SpecialTokens(
            endToken: try id("<|endoftext|>"), englishToken: try id("<|en|>"), noSpeechToken: try id("<|nospeech|>"),
            noTimestampsToken: try id("<|notimestamps|>"), specialTokenBegin: try id("<|endoftext|>"),
            startOfPreviousToken: try id("<|startofprev|>"), startOfTranscriptToken: try id("<|startoftranscript|>"),
            timeTokenBegin: try id("<|0.00|>"), transcribeToken: try id("<|transcribe|>"),
            translateToken: try id("<|translate|>"), whitespaceToken: try id("Ġ"))
        allLanguageTokens = Set(Constants.languageCodes.compactMap { Self.id("<|\($0)|>", base) })
    }

    /// An unknown name gives the number of the unknown token, so the way back must give the name again.
    private static func id(_ name: String, _ base: TokenizerWrapper) -> Int? {
        base.convertTokenToId(name).flatMap { base.convertIdToToken($0) == name ? $0 : nil }
    }

    func knows(language: String) -> Bool { Self.id("<|\(language)|>", base) != nil }
    func encode(text: String) -> [Int] { base.encode(text: text) }
    func decode(tokens: [Int]) -> String { base.decode(tokens: tokens) }
    func convertTokenToId(_ token: String) -> Int? { base.convertTokenToId(token) }
    func convertIdToToken(_ id: Int) -> String? { base.convertIdToToken(id) }

    /// Only for the time of single words, which the app does not ask for.
    func splitToWordTokens(tokenIds: [Int]) -> (words: [String], wordTokens: [[Int]]) {
        (tokenIds.map { decode(tokens: [$0]) }, tokenIds.map { [$0] })
    }
}
