import SwiftUI
import UniformTypeIdentifiers

/// The bytes of a chosen, pasted or dropped item before any image conversion (#14350).
///
/// Why: a provider's file must be read inside its callback, but converting it there could not be cancelled.
/// What: reads an image up to the image input limit and any other file up to 5 MB. `prepared()` is the only
/// way on to a draft: images come out converted, other files byte for byte.
/// Test: `AttachmentImageTests`.
struct RawAttachment: Sendable {
    let name: String
    let data: Data
    var type: UTType?
    var imageLimit = AttachmentImage.inputBytes

    init(name: String, data: Data, type: UTType? = nil, imageLimit: Int = AttachmentImage.inputBytes) {
        self.name = Self.named(name, type)
        self.data = data
        self.type = type
        self.imageLimit = imageLimit
    }

    init(file url: URL, name: String? = nil, type: UTType? = nil) throws {
        self.name = Self.named(name ?? url.lastPathComponent, type)
        self.type = type
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        guard let info = try? url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey]) else {
            throw AttachmentProblem(reason: .unavailable, name: self.name)
        }
        guard info.isRegularFile == true else { throw ChatError("Choose a file to attach.") }
        let image = Self.picture(self.name, type) || AttachmentImage.type(of: url) != nil
        let limit = image ? AttachmentImage.inputBytes : DraftAttachment.maxBytes
        guard (info.fileSize ?? 0) <= limit else { throw Self.oversize(self.name, image: image) }
        do {
            let file = try FileHandle(forReadingFrom: url)
            defer { try? file.close() }
            data = try file.read(upToCount: limit + 1) ?? Data()
        } catch { throw AttachmentProblem(reason: .unavailable, name: self.name) }
        guard data.count <= limit else { throw Self.oversize(self.name, image: image) }
    }

    func prepared() throws -> DraftAttachment {
        guard !data.isEmpty else { throw ChatError((name.isEmpty ? "This file" : "“" + name + "”") + " is empty. Choose another file.") }
        // The bytes come first: a photo named .svg is still a photo.
        let photo = AttachmentImage.type(of: data) != nil || AttachmentImage.hasPictureSignature(data)
        if !photo, Self.drawing(name, type) || data.prefix(1024).range(of: Data("<svg".utf8)) != nil {
            guard !AttachmentImage.svgCarriesPicture(data) else { throw AttachmentProblem(reason: .embedded, name: name) }
        } else if photo || Self.picture(name, type) {
            do {
                let image = try AttachmentImage.converted(data, limit: imageLimit,
                                                          raw: Self.types(name, type).first { $0.conforms(to: .rawImage) })
                return DraftAttachment(name: Self.renamed(name, to: image.type), data: image.data, type: image.type,
                                       firstFrameOnly: image.firstFrameOnly)
            } catch var problem as AttachmentProblem {
                problem.name = name
                throw problem
            }
        }
        guard data.count <= DraftAttachment.maxBytes else { throw Self.oversize(name, image: false) }
        return DraftAttachment(name: name, data: data, type: type)
    }

    /// Whether the name or the given type promises an image, so a damaged one is refused and not sent as it is.
    /// An SVG is text to the server; `prepared()` looks into it instead.
    private static func picture(_ name: String, _ type: UTType?) -> Bool {
        types(name, type).contains { $0.conforms(to: .image) && $0 != .svg }
            || AttachmentImage.suffixes.contains((name as NSString).pathExtension.lowercased())
    }

    private static func drawing(_ name: String, _ type: UTType?) -> Bool {
        ["svg", "svgz"].contains((name as NSString).pathExtension.lowercased()) || (name.isEmpty && type == .svg)
    }

    private static func types(_ name: String, _ type: UTType?) -> [UTType] {
        [type, UTType(filenameExtension: (name as NSString).pathExtension)].compactMap { $0 }
    }

    private static func named(_ name: String, _ type: UTType?) -> String {
        guard !name.isEmpty, (name as NSString).pathExtension.isEmpty, let ext = type?.preferredFilenameExtension else { return name }
        return name + "." + ext
    }

    static func renamed(_ name: String, to type: UTType) -> String {
        guard !name.isEmpty else { return name }
        let known = UTType(filenameExtension: (name as NSString).pathExtension)?.isDeclared == true
        return (known ? (name as NSString).deletingPathExtension : name) + (type == .png ? ".png" : ".jpg")
    }

    private static func oversize(_ name: String, image: Bool) -> any Error {
        if image { return AttachmentProblem(reason: .tooLarge, name: name) }
        return ChatError((name.isEmpty ? "This file" : "“" + name + "”") + " exceeds the 5 MB attachment limit.")
    }
}

/// Reads and converts away from the main thread, one item at a time, so only one image is decoded at once.
actor AttachmentWork {
    static let shared = AttachmentWork()

    func prepare(_ read: @Sendable () throws -> RawAttachment) throws -> DraftAttachment {
        try Task.checkCancellation()
        let raw = try read()
        try Task.checkCancellation()
        return try raw.prepared()
    }
}

/// Items on their way into one composer.
///
/// Why: a photo takes a moment to convert (#14350); the composer stays usable, Send waits, and an item that is
/// removed or whose thread is left must not appear later.
/// What: loads one item at a time in the order given. Each good item goes to `add`; the failures go to
/// `report` in one text when nothing is left. A removed item's result is dropped and never awaited.
/// Test: `AttachmentImportsTests`.
@MainActor @Observable
final class AttachmentImports {
    typealias Load = @MainActor () async throws -> DraftAttachment

    struct Item: Identifiable {
        let id = UUID()
        fileprivate var place: String?
        fileprivate var load: Load?
        fileprivate let add: @MainActor (DraftAttachment) -> Void
        fileprivate let report: @MainActor (String) -> Void
    }

    private(set) var items: [Item] = []
    @ObservationIgnored private var running: UUID?
    @ObservationIgnored private var task: Task<Void, Never>?
    @ObservationIgnored private var failures: [String] = []

    var busy: Bool { !items.isEmpty }

    /// Holds a place for each file that is still to be delivered. `fulfil` or `remove` must follow for each.
    func reserve(_ count: Int, add: @escaping @MainActor (DraftAttachment) -> Void,
                 report: @escaping @MainActor (String) -> Void) -> [UUID] {
        let new = (1...max(1, count)).map { Item(place: count > 1 ? "\($0) of \(count)" : nil, add: add, report: report) }
        items.append(contentsOf: new)
        return new.map(\.id)
    }

    func fulfil(_ id: UUID, _ load: @escaping Load) {
        guard let i = items.firstIndex(where: { $0.id == id }) else { return }
        items[i].load = load
        next()
    }

    func start(_ loads: [Load], add: @escaping @MainActor (DraftAttachment) -> Void,
               report: @escaping @MainActor (String) -> Void) {
        guard !loads.isEmpty else { return }
        for (id, load) in zip(reserve(loads.count, add: add, report: report), loads) { fulfil(id, load) }
    }

    func remove(_ id: UUID) {
        guard let item = items.first(where: { $0.id == id }) else { return }
        items.removeAll { $0.id == id }
        if running == id {
            task?.cancel()
            running = nil
        }
        finish(item)
        next()
    }

    /// Leaving the thread: nothing is added or reported afterwards.
    func cancelAll() {
        task?.cancel()
        running = nil
        items = []
        failures = []
    }

    private func next() {
        guard running == nil, let item = items.first(where: { $0.load != nil }), let load = item.load else { return }
        running = item.id
        task = Task {
            let result: Result<DraftAttachment, any Error>
            do { result = .success(try await load()) } catch { result = .failure(error) }
            guard running == item.id else { return } // removed meanwhile
            running = nil
            items.removeAll { $0.id == item.id }
            switch result {
            case .success(let file): item.add(file)
            case .failure(let error): failures.append(AttachmentProblem.text(for: error, place: item.place))
            }
            finish(item)
            next()
        }
    }

    /// `add` clears the thread's earlier message, so the failures are told after the last item.
    private func finish(_ item: Item) {
        guard items.isEmpty, !failures.isEmpty else { return }
        item.report(failures.joined(separator: "\n"))
        failures = []
    }
}

/// An item that is still being read or converted, with its remove control.
struct AttachmentPendingChip: View {
    let remove: () -> Void
    var body: some View {
        HStack(spacing: 7) {
            ProgressView().controlSize(.small).frame(width: 34, height: 34).accessibilityLabel("Preparing attachment")
            Button(action: remove) { Image(systemName: "xmark.circle.fill").foregroundStyle(Foundry.secondary) }
                .buttonStyle(.plain).accessibilityLabel("Cancel attachment")
        }.padding(5).background(Foundry.canvas, in: .rect(cornerRadius: 9))
    }
}
