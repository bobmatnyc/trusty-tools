import CryptoKit
import Foundation

public struct ModelFile: Equatable, Sendable {
    public let path: String
    public let bytes: Int64
    public let sha256: String
    /// Another place than the `source` of the manifest; the name in it is the last part of `path`. For models whose
    /// files come from two places, as Whisper does with its tokenizer.
    public let source: URL?

    public init(_ path: String, _ bytes: Int64, _ sha256: String, from source: URL? = nil) {
        self.source = source
        self.path = path
        self.bytes = bytes
        self.sha256 = sha256
    }
}

/// The exact files of one model at one revision.
public struct ModelManifest: Sendable {
    /// Also the name of its folder, so that another revision never mixes with this one.
    public let id: String
    public let source: URL
    public let files: [ModelFile]
    public var bytes: Int64 { files.reduce(0) { $0 + $1.bytes } }

    public func url(of file: ModelFile) -> URL {
        guard let other = file.source else { return source.appending(path: file.path) }
        return other.appending(path: (file.path as NSString).lastPathComponent)
    }

    /// Nil when the id or a path leaves the folder: files are written there, and later deleted.
    public init?(id: String, source: URL, files: [ModelFile]) {
        // A name with a dot in front is for the parts of a download.
        guard Self.isInside(id), !id.contains("/"), !id.hasPrefix("."), files.allSatisfy({ Self.isInside($0.path) }) else {
            return nil
        }
        self.id = id
        self.source = source
        self.files = files
    }

    /// Relative, and without an empty part, "." or "..".
    private static func isInside(_ path: String) -> Bool {
        path.split(separator: "/", omittingEmptySubsequences: false).allSatisfy { !["", ".", ".."].contains($0) }
    }

    /// The model host, and the file servers it redirects to.
    public static func allows(_ url: URL) -> Bool {
        guard url.scheme == "https", let host = url.host()?.lowercased() else { return false }
        return host == "huggingface.co" || host.hasSuffix(".hf.co")
    }
}

public protocol ModelHost: Sendable {
    /// Puts the content of `url` at `file`, where nothing is yet. Reports the bytes so far.
    /// Throws when it is cancelled.
    func fetch(_ url: URL, to file: URL, progress: @escaping @Sendable (Int64) -> Void) async throws
}

public enum ModelProblem: Error { case missing, damaged }

/// Why: only the files this build knows may ever run, and half a download must not look like a whole one.
/// What: downloads into a folder of its own, checks each file, and gives the folder its final name only
/// then. `verified` checks all files again, and that there are no others. Nothing here starts by itself.
/// One process and one store for each directory: a second one would delete the downloads and files of this one.
/// Test: `ModelStoreTests`
public actor ModelStore {
    public nonisolated let manifest: ModelManifest
    private let directory: URL
    private let host: any ModelHost
    private var running: Set<String> = []
    /// The folder has a wrong file, and perhaps it could not be deleted.
    private var isDamaged = false
    private static let prefix = ".partial-"

    /// `directory` belongs to one engine only.
    public init(_ manifest: ModelManifest, in directory: URL, host: any ModelHost) {
        self.manifest = manifest
        self.directory = directory
        self.host = host
    }

    private var folder: URL { directory.appending(path: manifest.id, directoryHint: .isDirectory) }

    public func isInstalled() -> Bool {
        removeLeftovers()
        return !isDamaged && FileManager.default.fileExists(atPath: folder.path)
    }

    /// Deletes what a crash or a quit left of a download. A download that runs now is not touched.
    public func removeLeftovers() {
        let names = (try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? []
        for name in names where name.hasPrefix(Self.prefix) && !running.contains(name) {
            try? FileManager.default.removeItem(at: directory.appending(path: name))
        }
    }

    /// Reports 0...1. Throws `ModelProblem.damaged` when a file is not the expected one.
    public func download(_ progress: @escaping @Sendable (Double) -> Void) async throws {
        let files = FileManager.default
        let name = Self.prefix + UUID().uuidString
        let partial = directory.appending(path: name, directoryHint: .isDirectory)
        running.insert(name)
        defer {
            try? files.removeItem(at: partial)
            running.remove(name)
        }
        try files.createDirectory(at: partial, withIntermediateDirectories: true)
        var kept = directory, values = URLResourceValues()
        values.isExcludedFromBackup = true
        try kept.setResourceValues(values)

        let total = Double(manifest.bytes)
        var done: Int64 = 0
        for file in manifest.files {
            try Task.checkCancellation()
            let target = partial.appending(path: file.path), before = done
            try files.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
            try await fetch(file, to: target) { bytes in
                progress(Double(before + min(bytes, file.bytes)) / total)
            }
            try Self.check(file, in: partial)
            done += file.bytes
        }
        try Task.checkCancellation()
        if files.fileExists(atPath: folder.path) { try files.removeItem(at: folder) }
        try files.moveItem(at: partial, to: folder)
        isDamaged = false
    }

    /// Stops as soon as more bytes come than the file has.
    private func fetch(_ file: ModelFile, to target: URL, progress: @escaping @Sendable (Int64) -> Void) async throws {
        let (excess, alarm) = AsyncStream.makeStream(of: Void.self)
        let url = manifest.url(of: file)
        try await withThrowingTaskGroup(of: Void.self) { [host] group in
            group.addTask {
                try await host.fetch(url, to: target) { bytes in
                    if bytes > file.bytes { alarm.yield() }
                    progress(bytes)
                }
            }
            group.addTask {
                for await _ in excess { throw ModelProblem.damaged }
                throw CancellationError()
            }
            // The first end counts, and it ends the other task.
            defer { group.cancelAll() }
            try await group.next()
        }
    }

    /// The folder with the model, after a check of every file. A damaged model is deleted, so that it can
    /// be downloaded again.
    public func verified() throws -> URL {
        guard FileManager.default.fileExists(atPath: folder.path) else { throw ModelProblem.missing }
        do {
            try checkNames()
            for file in manifest.files { try Self.check(file, in: folder) }
        } catch ModelProblem.damaged {
            isDamaged = true
            try? FileManager.default.removeItem(at: folder)
            throw ModelProblem.damaged
        }
        isDamaged = false
        return folder
    }

    /// Deletes all files of this engine, those of older revisions too.
    public func remove() throws {
        guard FileManager.default.fileExists(atPath: directory.path) else { return }
        try FileManager.default.removeItem(at: directory)
    }

    /// A library may load a file only because it is there, so an unknown one is damage too.
    private func checkNames() throws {
        var known: Set<String> = []
        for file in manifest.files {
            var path = file.path
            while !path.isEmpty {
                known.insert(path)
                path = (path as NSString).deletingLastPathComponent
            }
        }
        for path in try FileManager.default.subpathsOfDirectory(atPath: folder.path)
        where !known.contains(path) && !path.hasSuffix(".DS_Store") {
            throw ModelProblem.damaged
        }
    }

    private static func check(_ file: ModelFile, in folder: URL) throws {
        let url = folder.appending(path: file.path)
        let facts = try? FileManager.default.attributesOfItem(atPath: url.path)
        guard facts?[.type] as? FileAttributeType == .typeRegular,
              (facts?[.size] as? NSNumber)?.int64Value == file.bytes else { throw ModelProblem.damaged }
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        var hash = SHA256()
        while try autoreleasepool(invoking: {
            guard let data = try handle.read(upToCount: 1 << 20), !data.isEmpty else { return false }
            hash.update(data: data)
            return true
        }) { try Task.checkCancellation() }
        guard hash.finalize().map({ String(format: "%02x", $0) }).joined() == file.sha256 else {
            throw ModelProblem.damaged
        }
    }
}
