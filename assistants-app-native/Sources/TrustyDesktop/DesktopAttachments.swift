import AppKit
import ImageIO
import SwiftUI
import UniformTypeIdentifiers

enum DesktopAttachmentSource: Sendable {
    case file(URL)
    case content(Data, UTType, String?)

    static let supportedTypes: [NSPasteboard.PasteboardType] = [.fileURL, .png, .tiff, .init(UTType.jpeg.identifier), .init(UTType.heic.identifier), .init(UTType.pdf.identifier)]
    static let byteLimit = DraftAttachment.maxBytes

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
            return try await withCheckedThrowingContinuation { continuation in
                provider.loadFileRepresentation(forTypeIdentifier: format.identifier) { url, error in
                    do {
                        guard let url else { throw error ?? ChatError("This dropped item could not be read.") }
                        let file = try Self.file(url).load()
                        continuation.resume(returning: try Self.content(file.data, format, name ?? file.name).load())
                    } catch { continuation.resume(throwing: error) }
                }
            }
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
        return try await Task.detached { try Self.file(url).load() }.value
    }

    func load() throws -> DraftAttachment {
        switch self {
        case .file(let url):
            let access = url.startAccessingSecurityScopedResource()
            defer { if access { url.stopAccessingSecurityScopedResource() } }
            let info = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
            guard info.isRegularFile == true else { throw ChatError("Choose a file to attach.") }
            guard (info.fileSize ?? 0) <= Self.byteLimit else { throw Self.sizeError(url.lastPathComponent) }
            let handle = try FileHandle(forReadingFrom: url)
            defer { try? handle.close() }
            let data = try handle.read(upToCount: Self.byteLimit + 1) ?? Data()
            guard data.count <= Self.byteLimit else { throw Self.sizeError(url.lastPathComponent) }
            return DraftAttachment(name: url.lastPathComponent, data: data)
        case .content(let data, let format, let originalName):
            if format == .tiff {
                // Screenshot clipboard TIFF often expands to many times the size of the original PNG.
                guard let source = CGImageSourceCreateWithData(data as CFData, nil),
                      let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
                      let width = properties[kCGImagePropertyPixelWidth] as? Double,
                      let height = properties[kCGImagePropertyPixelHeight] as? Double,
                      width * height <= 64_000_000 else { throw ChatError("This clipboard image is too large or unreadable.") }
                let output = NSMutableData()
                guard let dest = CGImageDestinationCreateWithData(output, UTType.png.identifier as CFString, 1, nil)
                else { throw ChatError("Couldn’t convert the clipboard image.") }
                CGImageDestinationAddImageFromSource(dest, source, 0, nil)
                guard CGImageDestinationFinalize(dest) else { throw ChatError("Couldn’t convert the clipboard image.") }
                let name = originalName.map { ($0 as NSString).deletingPathExtension + ".png" }
                return try Self.content(output as Data, .png, name).load()
            }
            let fallback = format.conforms(to: .image) ? "Screenshot" : "Attachment"
            var name = originalName.flatMap { $0.isEmpty ? nil : ($0 as NSString).lastPathComponent } ?? fallback
            if (name as NSString).pathExtension.isEmpty, let ext = format.preferredFilenameExtension { name += "." + ext }
            guard data.count <= Self.byteLimit else { throw Self.sizeError(name) }
            return DraftAttachment(name: name, data: data)
        }
    }

    private static func sizeError(_ name: String) -> ChatError {
        ChatError("“" + name + "” exceeds the 5 MB attachment limit.")
    }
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
