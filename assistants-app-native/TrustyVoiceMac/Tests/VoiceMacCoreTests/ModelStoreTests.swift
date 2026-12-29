import CryptoKit
import Foundation
import Testing
@testable import VoiceMacCore

/// Answers with the given files and never touches the network.
actor FakeHost: ModelHost {
    var contents: [String: Data]
    private(set) var urls: [URL] = []
    var hangs = false
    /// Set to report more bytes than expected and then go on for a minute.
    var isEndless = false
    private(set) var wasStopped = false
    init(_ contents: [String: Data]) { self.contents = contents }
    func set(_ path: String, _ data: Data) { contents[path] = data }
    func setEndless() { isEndless = true }
    func setHangs(_ hangs: Bool) { self.hangs = hangs }

    func fetch(_ url: URL, to file: URL, progress: @escaping @Sendable (Int64) -> Void) async throws {
        urls.append(url)
        if hangs { try await Task.sleep(for: .seconds(60)) }
        if isEndless {
            progress(3_000_001)
            do {
                try await Task.sleep(for: .seconds(60))
            } catch {
                wasStopped = true
                throw error
            }
        }
        guard let data = contents.first(where: { url.path.hasSuffix("/" + $0.key) })?.value else { throw FakeError() }
        try data.write(to: file)
        progress(Int64(data.count))
    }
}

/// A small model in a folder of its own, deleted at the end of the test.
final class TemporaryModel: Sendable {
    static let contents = ["Encoder.mlmodelc/weights/weight.bin": Data(repeating: 7, count: 3_000_000),
                           "vocab.json": Data("{}".utf8)]
    let directory = FileManager.default.temporaryDirectory.appending(path: "ModelStoreTests-\(UUID().uuidString)")
    let host = FakeHost(TemporaryModel.contents)
    let store: ModelStore
    var folder: URL { directory.appending(path: "model-1") }

    init() {
        let files = Self.contents.sorted { $0.key < $1.key }.map {
            ModelFile($0.key, Int64($0.value.count), SHA256.hash(data: $0.value).map { String(format: "%02x", $0) }.joined())
        }
        store = ModelStore(ModelManifest(id: "model-1", source: URL(string: "https://huggingface.co/x/resolve/1/")!, files: files),
                           in: directory, host: host)
    }
    deinit { try? FileManager.default.removeItem(at: directory) }

    var names: [String] { (try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? [] }
    /// The same size with another content.
    func damageWeights() throws {
        try Data(repeating: 8, count: 3_000_000).write(to: folder.appending(path: "Encoder.mlmodelc/weights/weight.bin"))
    }
}

struct ModelStoreTests {
    let model = TemporaryModel()

    @Test func aCheckedDownloadIsInstalledOutsideTheBackup() async throws {
        #expect(await !model.store.isInstalled())
        #expect(await model.host.urls.isEmpty)
        try await model.store.download { #expect($0 >= 0 && $0 <= 1) }
        #expect(await model.store.isInstalled())
        #expect(try await model.store.verified().path == model.folder.path)
        #expect(model.names == ["model-1"])
        #expect(await model.host.urls.map(\.absoluteString) == [
            "https://huggingface.co/x/resolve/1/Encoder.mlmodelc/weights/weight.bin",
            "https://huggingface.co/x/resolve/1/vocab.json"])
        #expect(try model.directory.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
    }

    @Test(arguments: [Data(repeating: 8, count: 3_000_000), Data(repeating: 7, count: 2_999_999)])
    func aWrongFileIsNeverInstalled(data: Data) async throws {
        let path = "Encoder.mlmodelc/weights/weight.bin"
        await model.host.set(path, data)
        await #expect(throws: ModelProblem.damaged) { try await model.store.download { _ in } }
        #expect(await !model.store.isInstalled())
        #expect(model.names.isEmpty)
        await model.host.set(path, TemporaryModel.contents[path]!)
        try await model.store.download { _ in }
        #expect(await model.store.isInstalled())
    }

    @Test func aTooLargeFileStopsTheDownload() async throws {
        await model.host.setEndless()
        let download = Task { [model] in try await model.store.download { _ in } }
        for _ in 0..<3_000 where await !model.host.wasStopped { try await Task.sleep(for: .milliseconds(1)) }
        #expect(await model.host.wasStopped)
        download.cancel()
        await #expect(throws: ModelProblem.damaged) { try await download.value }
        #expect(model.names.isEmpty)
    }

    enum Damage: CaseIterable { case changed, missing, unknownFile, link }

    @Test(arguments: Damage.allCases) func aDamagedModelIsFoundBeforeItsUse(damage: Damage) async throws {
        try await model.store.download { _ in }
        let vocabulary = model.folder.appending(path: "vocab.json")
        switch damage {
        case .changed: try model.damageWeights()
        case .missing: try FileManager.default.removeItem(at: vocabulary)
        case .unknownFile:
            try FileManager.default.createDirectory(at: model.folder.appending(path: "CtcHead.mlmodelc"),
                                                    withIntermediateDirectories: false)
        case .link:
            try FileManager.default.removeItem(at: vocabulary)
            try FileManager.default.createSymbolicLink(at: vocabulary, withDestinationURL: URL(filePath: "/etc/hosts"))
        }
        await #expect(throws: ModelProblem.damaged) { try await model.store.verified() }
        #expect(await !model.store.isInstalled())
    }

    @Test func aCancelledDownloadLeavesNothing() async throws {
        await model.host.setHangs(true)
        let download = Task { [model] in try await model.store.download { _ in } }
        while await model.host.urls.isEmpty { try await Task.sleep(for: .milliseconds(1)) }
        #expect(await !model.store.isInstalled())
        // The look above must not delete a download that runs.
        #expect(model.names.count == 1)
        download.cancel()
        await #expect(throws: (any Error).self) { try await download.value }
        #expect(model.names.isEmpty)
        await model.host.setHangs(false)
        try await model.store.download { _ in }
        #expect(await model.store.isInstalled())
    }

    @Test func restsOfACrashAreDeletedAndNotUsed() async throws {
        let rest = model.directory.appending(path: ".partial-old")
        try FileManager.default.createDirectory(at: rest, withIntermediateDirectories: true)
        try Data([1]).write(to: rest.appending(path: "vocab.json"))
        #expect(await !model.store.isInstalled())
        #expect(model.names.isEmpty)
    }

    @Test func aRemovalDeletesOlderRevisionsToo() async throws {
        try await model.store.download { _ in }
        try FileManager.default.createDirectory(at: model.directory.appending(path: "model-0"), withIntermediateDirectories: true)
        try await model.store.remove()
        #expect(!FileManager.default.fileExists(atPath: model.directory.path))
        #expect(await !model.store.isInstalled())
    }

    @Test func onlyTheModelHostIsAllowed() throws {
        for good in ["https://huggingface.co/a", "https://us.aws.cdn.hf.co/b"] {
            #expect(ModelManifest.allows(try #require(URL(string: good))))
        }
        for bad in ["http://huggingface.co/a", "https://huggingface.co.example.org/a", "https://evilhf.co/a", "file:///a"] {
            #expect(!ModelManifest.allows(try #require(URL(string: bad))))
        }
    }

    @Test func theParakeetManifestsAreComplete() throws {
        #expect(ParakeetModel.v2.manifest.bytes == 464_413_247)
        #expect(ParakeetModel.v3.manifest.bytes == 483_105_645)
        for model in ParakeetModel.allCases {
            let manifest = model.manifest
            #expect(Set(manifest.files.map(\.path)).count == 21)
            #expect(manifest.files.allSatisfy { $0.sha256.count == 64 && !$0.path.contains("..") })
            #expect(ModelManifest.allows(manifest.source))
        }
    }

    @Test func theCreditsNameTheModelInUse() throws {
        let package = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let credits = try String(contentsOf: package.appending(path: "Licenses/Parakeet-CREDITS.txt"), encoding: .utf8)
        // .../FluidInference/<name>/resolve/<revision>/
        let parts = ParakeetModel.current.manifest.source.pathComponents
        #expect(credits.contains(parts[2]) && credits.contains(parts[4]))
        #expect(credits.contains("NVIDIA") && credits.contains("CC BY 4.0"))
    }
}
