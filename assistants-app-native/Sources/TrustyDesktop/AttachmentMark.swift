import SwiftUI
import UniformTypeIdentifiers

/// Why: an attachment needs no file name, and the chat shows what it is and not what it is called (#14329).
/// What: the kind of a file, from its name's extension or its given type, with its symbol and words.
/// Test: `AttachmentMarkTests`.
enum AttachmentKind: String {
    case image = "Image", pdf = "PDF", text = "Text", audio = "Audio", video = "Video", archive = "Archive", file = "File"

    init(name: String, type: UTType? = nil) {
        let named = UTType(filenameExtension: (name as NSString).pathExtension).flatMap { $0.isDeclared ? $0 : nil }
        guard let type = named ?? type else { self = .file; return }
        let kinds: [(UTType, Self)] = [(.image, .image), (.pdf, .pdf), (.audio, .audio), (.movie, .video), (.archive, .archive), (.text, .text)]
        self = kinds.first { type.conforms(to: $0.0) }?.1 ?? .file
    }

    var symbol: String {
        switch self {
        case .image: "photo"
        case .pdf: "doc.richtext"
        case .text: "doc.text"
        case .audio: "waveform"
        case .video: "film"
        case .archive: "doc.zipper"
        case .file: "doc"
        }
    }

    /// What VoiceOver reads: the file's name, or "Image attachment" for a file sent without one.
    static func label(name: String, type: UTType? = nil) -> String {
        let base = (name as NSString).deletingPathExtension
        let unnamed = base.isEmpty || base == DraftAttachment.unnamedImage || base == DraftAttachment.unnamedFile
        return unnamed ? AttachmentKind(name: name, type: type).rawValue + " attachment" : name
    }
}

extension DraftAttachment {
    static let unnamedImage = "image"
    static let unnamedFile = "attachment"

    var kind: AttachmentKind { AttachmentKind(name: name, type: type) }
    var label: String { AttachmentKind.label(name: name, type: type) }
    var contentType: UTType { UTType(filenameExtension: (uploadName as NSString).pathExtension) ?? type ?? .data }

    /// The server wants a name. One it cannot take, or none, becomes "image.jpg" or "attachment.pdf".
    var uploadName: String {
        let bad = CharacterSet.controlCharacters.union(CharacterSet(charactersIn: "/\\"))
        if !name.isEmpty, name != ".", name != "..", name.utf8.count <= 255, name.rangeOfCharacter(from: bad) == nil { return name }
        let named = UTType(filenameExtension: (name as NSString).pathExtension).flatMap { $0.isDeclared ? $0 : nil }
        let ext = (named ?? type).flatMap { $0 == .jpeg ? "jpg" : $0.preferredFilenameExtension }
        return (kind == .image ? Self.unnamedImage : Self.unnamedFile) + (ext.map { "." + $0 } ?? "")
    }
}

/// Said once in the composer while an attached file was an animation (#14350).
struct AttachmentAnimationNote: View {
    static let text = "Only the first picture of the animation is sent."
    let items: [DraftAttachment]
    static func shows(for items: [DraftAttachment]) -> Bool { items.contains(where: \.firstFrameOnly) }
    var body: some View {
        if Self.shows(for: items) { Text(Self.text).font(.caption).foregroundStyle(Foundry.secondary) }
    }
}

/// The files of a sent message as type marks, new or reloaded.
struct AttachmentMarks: View {
    let names: [String]
    var body: some View {
        ForEach(Array(names.enumerated()), id: \.offset) { _, name in
            let kind = AttachmentKind(name: name)
            Label(kind.rawValue, systemImage: kind.symbol).font(.caption).foregroundStyle(Foundry.secondary)
                .accessibilityElement(children: .ignore).accessibilityLabel(AttachmentKind.label(name: name))
        }
    }
}
