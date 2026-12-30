import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

/// Why: a photo is chosen for the conversation in which the picker was opened, also when another one is shown by the
/// time it closes; and closing it gives the text box back the focus it had (#14351).
/// What: the open picker, the conversation whose text box had the focus, and a count that asks the box to take it again.
/// Test: `PhonePhotoTests`.
struct PhotoPicking {
    struct Pick: Identifiable {
        let id = UUID()
        let key: ThreadKey
        let room: Int
    }

    var pick: Pick?
    private(set) var refocus = 0
    private var focused: ThreadKey?

    mutating func open(_ key: ThreadKey, room: Int, focused: Bool) {
        self.focused = focused ? key : nil
        pick = Pick(key: key, room: room)
    }

    /// Whether this answer counts: the picker can answer twice.
    mutating func answered(_ answer: Pick) -> Bool {
        guard pick?.id == answer.id else { return false }
        pick = nil
        return true
    }

    /// After a choice, Cancel or a swipe.
    mutating func closed(showing selection: ThreadKey?) {
        if let focused, focused == selection { refocus += 1 }
        focused = nil
    }
}

/// The system photo picker. It runs outside the app and hands over only the chosen photos, so it asks for no access.
struct PhotoLibraryPicker: UIViewControllerRepresentable {
    let room: Int
    let finish: ([NSItemProvider]) -> Void

    static func configuration(room: Int) -> PHPickerConfiguration {
        var configuration = PHPickerConfiguration()
        configuration.filter = .images
        configuration.selectionLimit = max(1, room) // 0 is "no limit" to the system.
        configuration.selection = .ordered
        configuration.preferredAssetRepresentationMode = .current // `AttachmentImage` converts; the system need not.
        return configuration
    }

    @MainActor final class Coordinator: NSObject, PHPickerViewControllerDelegate {
        var finish: ([NSItemProvider]) -> Void
        init(finish: @escaping ([NSItemProvider]) -> Void) { self.finish = finish }
        func picker(_ picker: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
            finish(results.map(\.itemProvider))
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(finish: finish) }
    func makeUIViewController(context: Context) -> PHPickerViewController {
        let picker = PHPickerViewController(configuration: Self.configuration(room: room))
        picker.delegate = context.coordinator
        return picker
    }
    func updateUIViewController(_ picker: PHPickerViewController, context: Context) { context.coordinator.finish = finish }
}

/// Why: a photo can come without a name, and one from iCloud can fail or take long (#14351).
/// What: names each chosen photo and hands it to the import of every other attachment, which converts it.
/// Test: `PhonePhotoTests`.
enum PhonePhotoImport {
    @MainActor static func loads(_ photos: [NSItemProvider], at time: Date = .now) -> [AttachmentImports.Load] {
        zip(photos, names(for: photos.map(\.suggestedName), at: time)).map { photo, name in
            return { try await load(photo, name: name) }
        }
    }

    /// The photo's own name, or the time it was chosen, with a number when several come without one.
    static func names(for suggested: [String?], at time: Date) -> [String] {
        let own = suggested.map { ($0 ?? "").trimmingCharacters(in: .whitespacesAndNewlines) }
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US_POSIX")
        format.dateFormat = "yyyy-MM-dd HH-mm-ss"
        let base = "Photo " + format.string(from: time), several = own.filter(\.isEmpty).count > 1
        var number = 0
        return own.map { name in
            guard name.isEmpty else { return name }
            number += 1
            return several ? base + " \(number)" : base
        }
    }

    /// The still picture. A Live Photo offers its bundle and its video too.
    static func picture(in types: [String]) -> String? {
        types.first { UTType($0)?.conforms(to: .image) == true }
    }

    @MainActor private static func load(_ photo: NSItemProvider, name: String) async throws -> DraftAttachment {
        let failed = ChatError("“\(name)” couldn’t be loaded from Photos. Check your internet connection, then choose it again.")
        guard let type = picture(in: photo.registeredTypeIdentifiers) else { throw failed }
        do {
            return try await PhoneAttachmentImport.load(photo, as: type, name: name)
        } catch let problem as AttachmentProblem where problem.reason != .unavailable {
            throw problem // It arrived, and its own sentence says what is wrong with it.
        } catch { throw failed }
    }
}

extension DraftBox {
    static let full = "Attach up to five files per message."

    /// How many more files the next message of this conversation can take.
    func room(_ key: ThreadKey) -> Int {
        max(0, DraftAttachment.maxCount - imports(key).items.count - attachments[key, default: []].count)
    }

    /// All of the files or none, with the reason in the message box. No files change nothing.
    func take(_ loads: [AttachmentImports.Load], for key: ThreadKey) {
        if loads.count <= room(key) { imports(key).start(loads) } else { refuse(key) }
    }

    /// Nil when no picker may open; the message box then says why.
    func roomToPick(_ key: ThreadKey) -> Int? {
        let room = self.room(key)
        if room == 0 { refuse(key) }
        return room == 0 ? nil : room
    }

    /// In the message box, not in the transcript: the opened editor covers that.
    private func refuse(_ key: ThreadKey) {
        let imports = self.imports(key)
        // It stands there already, so no change makes VoiceOver say it again.
        guard imports.notice?.contains(Self.full) != true else { return AttachmentNews.say(Self.full) }
        imports.notice = [imports.notice, Self.full].compactMap { $0 }.joined(separator: "\n")
    }
}

/// Why: with VoiceOver the progress ring and the previews appear unseen (#14351).
/// What: the state of one conversation's files, and the words for a change. A change of conversation has none.
/// Test: `PhonePhotoTests`.
struct AttachmentNews: Equatable {
    let key: ThreadKey
    let waiting: Int
    let attached: Int
    let notice: String?

    @MainActor init(_ box: DraftBox, _ key: ThreadKey) {
        let imports = box.imports(key)
        self.key = key
        waiting = imports.items.count
        attached = box.attachments[key]?.count ?? 0
        notice = imports.notice
    }

    func words(after old: Self) -> String? {
        guard old.key == key else { return nil }
        if waiting > old.waiting { return "Preparing \(Self.files(waiting)). You can send when ready." }
        let problem = notice == old.notice ? nil : notice
        // A small photo can be ready before the wait was seen.
        guard waiting == 0, old.waiting > 0 || attached > old.attached else { return problem }
        return [attached == 0 ? "No files attached." : Self.files(attached) + " attached.", problem].compactMap { $0 }.joined(separator: " ")
    }

    private static func files(_ count: Int) -> String { count == 1 ? "1 file" : "\(count) files" }

    /// High priority: the focus moves when the picker closes, and that would cut it off.
    @MainActor static func say(_ words: String) {
        var words = AttributedString(words)
        words.accessibilitySpeechAnnouncementPriority = .high
        AccessibilityNotification.Announcement(words).post()
    }
}
