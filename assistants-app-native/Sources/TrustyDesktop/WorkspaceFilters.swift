import Foundation
import UniformTypeIdentifiers

enum AssetTab: String, CaseIterable, Identifiable {
    case assistants = "Assistants", projects = "Projects", threads = "Threads", media = "Media"
    var id: Self { self }
    /// The phone's gateway serves threads and files, and no assistant or project settings (#14212).
    static let browsers: [Self] = [.threads, .media]
    #if os(macOS)
    static let first = Self.assistants
    #else
    static let first = Self.threads
    #endif
    var symbol: String {
        switch self {
        case .assistants: "person.2"
        case .projects: "folder"
        case .threads: "bubble.left.and.bubble.right"
        case .media: "photo.on.rectangle"
        }
    }
}

enum ThreadOrder: String, CaseIterable {
    case modified = "Date", created = "Date created", name = "Name", project = "Project"

    func precedes(_ a: ThreadItem, _ b: ThreadItem) -> Bool {
        if self == .project {
            let comparison = a.project.localizedStandardCompare(b.project)
            if comparison != .orderedSame { return comparison == .orderedAscending }
        }
        if self == .modified || self == .created || self == .project {
            let left = self == .created ? a.created : (a.updated ?? a.created)
            let right = self == .created ? b.created : (b.updated ?? b.created)
            if left != right { return (left ?? -.infinity) > (right ?? -.infinity) }
        }
        let name = a.name.localizedStandardCompare(b.name)
        return name == .orderedSame ? (a.assistant, a.id) < (b.assistant, b.id) : name == .orderedAscending
    }
}

enum AssetFileOrder: String, CaseIterable {
    case shared = "Date shared", modified = "Last modified", created = "Date created", name = "Name"

    func date(_ file: WorkspaceFile) -> Date? {
        switch self {
        case .shared: file.submittedAt
        case .modified: file.modifiedAt
        case .created: file.createdAt
        case .name: nil
        }
    }
    func precedes(_ a: WorkspaceFile, _ b: WorkspaceFile) -> Bool {
        if a.isDirectory != b.isDirectory { return a.isDirectory }
        let left = date(a), right = date(b)
        if left != right { return (left ?? .distantPast) > (right ?? .distantPast) }
        let names = a.name.localizedStandardCompare(b.name)
        return names == .orderedSame ? a.id.lexicographicallyPrecedes(b.id) : names == .orderedAscending
    }
}

enum FileCategory: String, CaseIterable {
    case all = "All types", image = "Images", video = "Video", audio = "Audio", document = "Documents", other = "Other"

    init(_ file: WorkspaceFile) {
        let ext = (file.name as NSString).pathExtension.lowercased()
        let type = UTType(filenameExtension: ext)
        if type?.conforms(to: .image) == true { self = .image }
        else if type?.conforms(to: .movie) == true { self = .video }
        else if type?.conforms(to: .audio) == true { self = .audio }
        else if type?.conforms(to: .text) == true || ["md", "pdf", "doc", "docx", "xlsx", "pptx", "pages", "numbers", "key"].contains(ext) { self = .document }
        else { self = .other }
    }

    var icon: String {
        switch self {
        case .image: "photo"
        case .video: "film"
        case .audio: "waveform"
        case .all, .document, .other: "doc"
        }
    }
}
