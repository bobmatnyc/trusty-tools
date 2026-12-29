import CryptoKit
import Foundation
import LocalSpeech

/// Answers with the given files and never touches the network.
public actor FakeHost: ModelHost {
    private var contents: [String: Data]
    public private(set) var urls: [URL] = []
    private var hangs = false
    private var hangingPath: String?
    private var failure: (any Error)?
    /// Set to report more bytes than expected and then go on for a minute.
    private var isEndless = false
    public private(set) var wasStopped = false

    public init(_ contents: [String: Data]) { self.contents = contents }
    public func set(_ path: String, _ data: Data) { contents[path] = data }
    public func setEndless() { isEndless = true }
    public func setHangs(_ hangs: Bool) { self.hangs = hangs }
    /// Hangs at this file only.
    public func setHangs(at path: String) { hangingPath = path }
    public func setFailure(_ error: (any Error)?) { failure = error }

    public func fetch(_ url: URL, to file: URL, progress: @escaping @Sendable (Int64) -> Void) async throws {
        urls.append(url)
        if hangs || hangingPath.map({ url.path.hasSuffix($0) }) == true { try await Task.sleep(for: .seconds(60)) }
        if let failure { throw failure }
        if isEndless {
            progress(3_000_001)
            do {
                try await Task.sleep(for: .seconds(60))
            } catch {
                wasStopped = true
                throw error
            }
        }
        guard let data = contents.first(where: { url.path.hasSuffix("/" + $0.key) })?.value else { throw FakeFault() }
        try data.write(to: file)
        progress(Int64(data.count))
    }
}

/// A small model in a folder of its own, deleted at the end of the test.
public final class TemporaryModel: Sendable {
    public static let contents = ["Encoder.mlmodelc/weights/weight.bin": Data(repeating: 7, count: 3_000_000),
                                  "vocab.json": Data("{}".utf8)]
    public let directory = FileManager.default.temporaryDirectory.appending(path: "TemporaryModel-\(UUID().uuidString)")
    public let host = FakeHost(TemporaryModel.contents)
    public let store: ModelStore
    public var folder: URL { directory.appending(path: "model-1") }

    public init() {
        let files = Self.contents.sorted { $0.key < $1.key }.map {
            ModelFile($0.key, Int64($0.value.count), SHA256.hash(data: $0.value).map { String(format: "%02x", $0) }.joined())
        }
        store = ModelStore(ModelManifest(id: "model-1", source: URL(string: "https://huggingface.co/x/resolve/1/")!, files: files)!,
                           in: directory, host: host)
    }
    deinit { try? FileManager.default.removeItem(at: directory) }

    public var names: [String] { (try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? [] }
    /// The same size with another content.
    public func damageWeights() throws {
        try Data(repeating: 8, count: 3_000_000).write(to: folder.appending(path: "Encoder.mlmodelc/weights/weight.bin"))
    }
}
