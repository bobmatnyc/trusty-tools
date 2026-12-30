import Foundation

@MainActor public protocol VocabularyStore: AnyObject {
    /// Empty when nothing was saved yet. Throws when something is there that cannot be used.
    func load() throws -> Vocabulary
    func save(_ vocabulary: Vocabulary) throws
    /// Keeps what cannot be used under another name, so that a new list can be saved. Returns that name.
    func setAside() throws -> String
}

/// Why: the words must survive a restart, and a damaged list must not be lost without a word.
/// What: one JSON file that only the user can read. The new file takes the place of the old one in one step. Each reading
/// checks the words by the same rules as an entry.
/// Test: `VocabularyFileTests`
@MainActor public final class VocabularyFile: VocabularyStore {
    private struct Content: Codable {
        var version = 1
        let words: [VocabularyWord]
    }
    private let file: URL

    public init(_ file: URL) { self.file = file }

    public func load() throws -> Vocabulary {
        let data: Data
        do {
            data = try Data(contentsOf: file)
        } catch CocoaError.fileReadNoSuchFile {
            return Vocabulary()
        }
        let content = try JSONDecoder().decode(Content.self, from: data)
        // A later build can mean something else by it.
        guard content.version == 1 else { throw CocoaError(.fileReadCorruptFile) }
        return try Vocabulary(checking: content.words)
    }

    public func save(_ vocabulary: Vocabulary) throws {
        let files = FileManager.default
        try files.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        let data = try encoder.encode(Content(words: vocabulary.words))
        try data.write(to: file, options: .atomic)
        // The words are saved already; a file system without permissions must not undo that.
        try? files.setAttributes([.posixPermissions: 0o600], ofItemAtPath: file.path(percentEncoded: false))
    }

    public func setAside() throws -> String {
        let folder = file.deletingLastPathComponent(), name = file.deletingPathExtension().lastPathComponent
        for number in 1...1_000 {
            let other = folder.appending(path: "\(name) damaged \(number).\(file.pathExtension)")
            // Never over an older one.
            guard !FileManager.default.fileExists(atPath: other.path(percentEncoded: false)) else { continue }
            try FileManager.default.moveItem(at: file, to: other)
            return other.lastPathComponent
        }
        throw CocoaError(.fileWriteFileExists)
    }
}
