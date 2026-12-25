import AppKit
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

enum DesktopAttachmentSource: Sendable {
    case file(URL)
    case content(Data, UTType, String?)

    static let supportedTypes: [NSPasteboard.PasteboardType] = [.fileURL, .png, .tiff, .init(UTType.jpeg.identifier), .init(UTType.heic.identifier), .init(UTType.pdf.identifier)]

    // Called only for an explicit paste or drop. Prefer Finder's URL over its text or icon representations.
    @MainActor static func items(from board: NSPasteboard) -> [Self] {
        (board.pasteboardItems ?? []).compactMap { item in
            if let urlText = item.string(forType: .fileURL), let url = URL(string: urlText), url.isFileURL {
                return .file(url)
            }
            guard let type = item.availableType(from: Array(supportedTypes.dropFirst())),
                  let data = item.data(forType: type), let format = UTType(type.rawValue) else { return nil }
            return .content(data, format, nil)
        }
    }

    @MainActor static func loadDrop(_ provider: NSItemProvider) async throws -> DraftAttachment {
        let fileURL = provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier)
        let format = fileURL ? UTType.fileURL : provider.registeredTypeIdentifiers.compactMap { UTType($0) }.first { $0.conforms(to: .data) }
        guard let format else { throw ChatError("This dropped item could not be read.") }
        if !fileURL {
            let name = provider.suggestedName
            // File representations can be promised. Read within the callback while the temporary URL is valid.
            let raw: RawAttachment = try await withCheckedThrowingContinuation { continuation in
                provider.loadFileRepresentation(forTypeIdentifier: format.identifier) { url, error in
                    continuation.resume(with: Result {
                        guard let url else { throw error ?? ChatError("This dropped item could not be read.") }
                        return try RawAttachment(file: url, name: name, type: format)
                    })
                }
            }
            return try await AttachmentWork.shared.prepare { raw }
        }
        let data: Data = try await withCheckedThrowingContinuation { continuation in
            provider.loadDataRepresentation(forTypeIdentifier: format.identifier) { data, error in
                if let data { continuation.resume(returning: data) }
                else { continuation.resume(throwing: error ?? ChatError("This dropped item could not be read.")) }
            }
        }
        guard let url = URL(dataRepresentation: data, relativeTo: nil), url.isFileURL else {
            throw ChatError("This dropped file has no local URL.")
        }
        return try await AttachmentWork.shared.prepare { try RawAttachment(file: url) }
    }

    /// The item's own bytes; `prepared()` converts an image (#14350).
    func raw() throws -> RawAttachment {
        switch self {
        case .file(let url): return try RawAttachment(file: url)
        case .content(let data, let format, let original):
            let name = original.map { ($0 as NSString).lastPathComponent } ?? ""
            // A clipboard TIFF of a screenshot is many times the size of its PNG.
            return RawAttachment(name: name.isEmpty ? (format.conforms(to: .image) ? "Screenshot" : "Attachment") : name, data: data,
                                 type: format, imageLimit: format == .tiff ? AttachmentImage.clipboardBytes : AttachmentImage.inputBytes)
        }
    }

    func load() throws -> DraftAttachment { try raw().prepared() }
}

private extension DraftAttachment {
    var contentType: UTType {
        UTType(filenameExtension: (name as NSString).pathExtension) ?? .data
    }

    func thumbnail() -> CGImage? {
        guard contentType.conforms(to: .image) || contentType == .pdf,
              let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
        let options: [CFString: Any] = [kCGImageSourceCreateThumbnailFromImageAlways: true,
                                        kCGImageSourceCreateThumbnailWithTransform: true,
                                        kCGImageSourceShouldCacheImmediately: true,
                                        kCGImageSourceThumbnailMaxPixelSize: 90]
        return CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
    }
}

enum DesktopAttachmentExport {
    static func file(for item: DraftAttachment) throws -> URL {
        // Keep the file alive for Finder and other recipients after the draft has been sent.
        let directory = FileManager.default.temporaryDirectory.appending(path: "Trusty Attachments")
            .appending(path: item.id.uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                               attributes: [.posixPermissions: 0o700])
        let name = (item.name as NSString).lastPathComponent
        guard !name.isEmpty, name != ".", name != ".." else { throw ChatError("Invalid attachment filename.") }
        let url = directory.appendingPathComponent(name)
        try item.data.write(to: url, options: .atomic)
        return url
    }

    @MainActor static func copy(_ item: DraftAttachment, file: URL, to board: NSPasteboard) {
        let object = NSPasteboardItem()
        object.setString(file.absoluteString, forType: .fileURL)
        if item.contentType.conforms(to: .image) || item.contentType == .pdf {
            object.setData(item.data, forType: .init(item.contentType.identifier))
        }
        board.clearContents()
        board.writeObjects([object])
    }
}

struct DesktopAttachmentChip: View {
    let item: DraftAttachment
    let remove: () -> Void
    let report: (String) -> Void
    @State private var preview: CGImage?

    var body: some View {
        HStack(spacing: 7) {
            Group {
                if let preview {
                    Image(decorative: preview, scale: 2).resizable().scaledToFill()
                } else {
                    Image(systemName: item.contentType.conforms(to: .image) ? "photo" : "doc")
                        .foregroundStyle(Foundry.secondary)
                }
            }.frame(width: 34, height: 34).clipShape(.rect(cornerRadius: 5))
            VStack(alignment: .leading, spacing: 2) {
                Text(item.name).font(.caption.weight(.medium)).lineLimit(1).truncationMode(.middle)
                Text(item.data.count.formatted(.byteCount(style: .file))).font(.caption2).foregroundStyle(Foundry.secondary)
            }
            Button(action: remove) { Image(systemName: "xmark.circle.fill").foregroundStyle(Foundry.secondary) }
                .buttonStyle(.plain).accessibilityLabel("Remove " + item.name).help("Remove attachment")
        }
        .padding(5).background(Foundry.canvas, in: .rect(cornerRadius: 9)).contentShape(.rect)
        .help(item.name)
        .contextMenu {
            Button("Copy Attachment", systemImage: "doc.on.doc") {
                Task {
                    do {
                        let url = try await Task.detached { try DesktopAttachmentExport.file(for: item) }.value
                        DesktopAttachmentExport.copy(item, file: url, to: .general)
                    } catch { report(error.localizedDescription) }
                }
            }
            Button("Remove", systemImage: "xmark", action: remove)
        }
        .onDrag {
            let provider = NSItemProvider()
            provider.suggestedName = item.name
            provider.registerDataRepresentation(for: .fileURL, visibility: .all) { completion in
                do { completion(try DesktopAttachmentExport.file(for: item).dataRepresentation, nil) }
                catch { completion(nil, error) }
                return nil
            }
            provider.registerFileRepresentation(for: item.contentType, visibility: .all, openInPlace: false) { completion in
                do { completion(try DesktopAttachmentExport.file(for: item), false, nil) }
                catch { completion(nil, false, error) }
                return nil
            }
            return provider
        }
        .task(id: item.id) { preview = await Task.detached { item.thumbnail() }.value }
    }
}
