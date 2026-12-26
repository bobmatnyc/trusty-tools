import ContactsUI
import ImageIO
import SwiftUI

/// The user's own picture beside the gear (#14212).
///
/// Why: Sign in with Apple gives no photo, and the app needs no access to the contacts for one small picture.
/// What: one new JPEG on this device, 256 points square, without the metadata of the original. It is unreadable while the device
/// is locked and never in a backup. Nothing about the contact is kept, sent or logged.
/// Test: `PhoneSettingsTests`.
@MainActor @Observable final class AvatarPicture {
    static let side = 256
    private(set) var image: UIImage?
    @ObservationIgnored private let file: URL
    /// Written in full before it replaces `file`, so a full disk or an ended app leaves the old picture.
    private var next: URL { file.appendingPathExtension("new") }

    init(file: URL = .applicationSupportDirectory.appending(path: "avatar.jpg")) { self.file = file }

    func load() {
        if image == nil, let data = try? Data(contentsOf: file) { image = UIImage(data: data) }
    }

    func use(_ data: Data) throws {
        guard let small = Self.small(data), let made = UIImage(data: small) else {
            throw ChatError("This picture could not be read. Your picture is not changed.")
        }
        do {
            try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            // Out of the backup before it holds anything; the move keeps that and the protection.
            try Data().write(to: next, options: .completeFileProtection)
            var target = next, values = URLResourceValues()
            values.isExcludedFromBackup = true
            try target.setResourceValues(values)
            try small.write(to: next, options: .completeFileProtection)
            guard rename(next.path, file.path) == 0 else { throw CocoaError(.fileWriteUnknown) }
        } catch {
            try? FileManager.default.removeItem(at: next)
            throw ChatError("The picture could not be saved on this device.")
        }
        image = made
    }

    func remove() throws {
        for url in [next, file] {
            do { try FileManager.default.removeItem(at: url) }
            catch CocoaError.fileNoSuchFile {}
            catch { throw ChatError("The picture could not be removed. Try again.") }
        }
        image = nil
    }

    /// The middle square, drawn anew.
    static func small(_ data: Data) -> Data? {
        let options = [kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceCreateThumbnailWithTransform: true,
                       kCGImageSourceThumbnailMaxPixelSize: side * 4] as CFDictionary
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              let picture = CGImageSourceCreateThumbnailAtIndex(source, 0, options) else { return nil }
        let width = CGFloat(picture.width), height = CGFloat(picture.height), side = CGFloat(side)
        let scale = side / min(width, height)
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        return UIGraphicsImageRenderer(size: CGSize(width: side, height: side), format: format).jpegData(withCompressionQuality: 0.85) { _ in
            UIImage(cgImage: picture).draw(in: CGRect(x: (side - width * scale) / 2, y: (side - height * scale) / 2,
                                                      width: width * scale, height: height * scale))
        }
    }
}

struct AvatarCircle: View {
    let avatar: UserAvatar
    let picture: UIImage?
    var side: CGFloat = 32

    var body: some View {
        ZStack {
            Circle().fill(Foundry.accent)
            if let picture { Image(uiImage: picture).resizable().scaledToFill() }
            else if avatar.initials.isEmpty { Image(systemName: "person.fill").font(.system(size: side * 0.45, weight: .semibold)) }
            else { Text(avatar.initials).font(.system(size: side * 0.42, weight: .semibold)).lineLimit(1) }
        }
        .foregroundStyle(Foundry.inverse).frame(width: side, height: side).clipShape(Circle())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(avatar.label).accessibilityAddTraits(.isImage)
    }
}

/// The gear, and to its right the avatar, which only shows who is signed in.
struct PhoneGear: View {
    let avatar: UserAvatar
    let picture: UIImage?
    let open: () -> Void

    var body: some View {
        HStack(spacing: 0) {
            Button(action: open) { Image(systemName: "gearshape").frame(width: 44, height: 44).contentShape(Rectangle()) }
                .accessibilityLabel("Settings").accessibilityIdentifier("phone.settings")
            AvatarCircle(avatar: avatar, picture: picture).accessibilityIdentifier("phone.avatar")
        }
    }
}

struct AvatarPage: View {
    let avatar: UserAvatar
    let picture: AvatarPicture
    @State private var choosing = false
    @State private var problem: String?

    var body: some View {
        Form {
            Section {
                AvatarCircle(avatar: avatar, picture: picture.image, side: 112).frame(maxWidth: .infinity).padding(.vertical, 8)
            }.listRowBackground(Color.clear)
            Section {
                Button("Choose from Contacts", systemImage: "person.crop.circle") { problem = nil; choosing = true }
                if picture.image != nil {
                    Button("Remove picture", systemImage: "trash", role: .destructive) {
                        problem = nil
                        do { try picture.remove() } catch { problem = error.localizedDescription }
                    }
                }
                if let problem { Text(problem).foregroundStyle(Foundry.secondary) }
            } footer: {
                Text("Choose your own contact card. Only a small copy of its picture is kept, on this device. Trusty does not read your contacts.")
            }
        }
        .navigationTitle("Your picture")
        .background {
            ContactPicturePicker(shown: $choosing) { data in
                guard let data else { problem = "This contact has no picture."; return }
                do { try picture.use(data) } catch { problem = error.localizedDescription }
            }
        }
    }
}

/// Apple's contact picker. It runs outside the app, so there is no permission question, and it hands over one contact.
///
/// What: takes that contact's picture, nil without one, and nothing else. An empty view controller presents it, because
/// the picker closes itself and would take a SwiftUI sheet with it.
struct ContactPicturePicker: UIViewControllerRepresentable {
    @Binding var shown: Bool
    let picked: (Data?) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(self) }
    func makeUIViewController(context: Context) -> UIViewController { UIViewController() }

    func updateUIViewController(_ host: UIViewController, context: Context) {
        let coordinator = context.coordinator
        coordinator.parent = self
        guard shown, !coordinator.presenting else { return }
        coordinator.presenting = true
        Task { @MainActor in
            let picker = CNContactPickerViewController()
            picker.delegate = coordinator
            host.present(picker, animated: true)
        }
    }

    @MainActor final class Coordinator: NSObject, @preconcurrency CNContactPickerDelegate {
        var parent: ContactPicturePicker
        var presenting = false
        init(_ parent: ContactPicturePicker) { self.parent = parent }

        static func picture(of contact: CNContact) -> Data? {
            for (key, value) in [(CNContactThumbnailImageDataKey, \CNContact.thumbnailImageData), (CNContactImageDataKey, \.imageData)]
            where contact.isKeyAvailable(key) {
                if let data = contact[keyPath: value] { return data }
            }
            return nil
        }

        func contactPicker(_ picker: CNContactPickerViewController, didSelect contact: CNContact) {
            end()
            parent.picked(Self.picture(of: contact))
        }

        func contactPickerDidCancel(_ picker: CNContactPickerViewController) { end() }

        private func end() {
            presenting = false
            parent.shown = false
        }
    }
}
