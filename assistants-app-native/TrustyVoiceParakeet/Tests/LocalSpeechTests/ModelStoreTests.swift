import CryptoKit
import Foundation
import LocalSpeech
import LocalSpeechFakes
import Testing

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
        await eventually { await model.host.wasStopped }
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
        await eventually { await !model.host.urls.isEmpty }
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

    @Test func aFileCanComeFromAnotherPlaceAndIsCheckedToo() async throws {
        let data = Data("words".utf8), sum = SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
        let other = URL(string: "https://huggingface.co/y/resolve/2/")!
        let host = FakeHost(["resolve/2/tokenizer.json": data])
        let manifest = ModelManifest(id: "model-2", source: URL(string: "https://huggingface.co/x/resolve/1/")!,
                                     files: [ModelFile("tokenizer/tokenizer.json", 5, sum, from: other)])!
        let store = ModelStore(manifest, in: model.directory, host: host)
        try await store.download { _ in }
        #expect(await host.urls.map(\.absoluteString) == ["https://huggingface.co/y/resolve/2/tokenizer.json"])
        let file = try await store.verified().appending(path: "tokenizer/tokenizer.json")
        #expect(try Data(contentsOf: file) == data)
        try Data("other".utf8).write(to: file)
        await #expect(throws: ModelProblem.damaged) { try await store.verified() }
    }

    @Test func aManifestThatLeavesItsFolderIsRefused() throws {
        let source = try #require(URL(string: "https://huggingface.co/x/resolve/1/"))
        func manifest(_ id: String, _ path: String) -> ModelManifest? {
            ModelManifest(id: id, source: source, files: [ModelFile("vocab.json", 1, ""), ModelFile(path, 1, "")])
        }
        #expect(manifest("model-1", "a.mlmodelc/weights/weight..bin") != nil)
        for path in ["", "/", "/etc/hosts", "..", "../other", "a/../../other", "a//b", "a/", "./a"] {
            #expect(manifest("model-1", path) == nil, "path \(path)")
        }
        for id in ["", "/", "/tmp", ".", "..", "../Whisper", "a/b", ".partial-1"] {
            #expect(manifest(id, "vocab.json") == nil, "id \(id)")
        }
    }

    /// A settings page shows both before anything exists.
    @Test func theNameAndTheSizeNeedNoEngine() {
        #expect(ParakeetModel.v2.name == "Parakeet TDT 0.6B v2")
        #expect(ParakeetModel.v2.bytes == 464_413_247)
        #expect(ParakeetModel.v3.bytes == 483_105_645)
        #expect(ParakeetModel.current.name.contains("Parakeet"))
    }

    /// An app copies these files into its bundle; three of them are links.
    @Test(arguments: [("Parakeet-CREDITS.txt", "Fluid Inference"), ("CC-BY-4.0.txt", "Creative Commons Attribution 4.0"),
                      ("FluidAudio-LICENSE.txt", "Apache License"), ("fastcluster-LICENSE.txt", "Google Inc")])
    func theLicensesAreThere(name: String, words: String) throws {
        let package = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        #expect(try String(contentsOf: package.appending(path: "Licenses/\(name)"), encoding: .utf8).contains(words))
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
