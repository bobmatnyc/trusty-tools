import PhotosUI
import SwiftUI
import UIKit
import UniformTypeIdentifiers
import XCTest
@testable import Trusty

@MainActor @Observable private final class BoxState {
    var editing = false
    var refocus = 0
}

private struct FocusBox: View {
    @Bindable var state: BoxState
    var body: some View {
        PhoneDraftEditor(text: .constant("Keep these words"), editing: $state.editing, refocus: state.refocus) { _ in }
    }
}

/// Photos chosen from the library (#14351). The picker itself runs outside the app, so a test stands in for its answer.
@MainActor final class PhonePhotoTests: XCTestCase {
    private let one = ThreadKey(assistant: "sample", thread: "one")
    private let two = ThreadKey(assistant: "sample", thread: "two")
    private var window: UIWindow?

    override func tearDown() async throws {
        window?.isHidden = true
        window = nil
    }

    private func picture() -> Data {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        return UIGraphicsImageRenderer(size: CGSize(width: 60, height: 40), format: format).jpegData(withCompressionQuality: 0.9) { context in
            UIColor.red.setFill()
            context.fill(CGRect(x: 0, y: 0, width: 60, height: 40))
        }
    }

    /// A photo as the picker gives it; without data it cannot be loaded.
    private func photo(_ name: String? = nil, data: Data?, after seconds: Double = 0) -> NSItemProvider {
        let provider = NSItemProvider()
        provider.suggestedName = name
        provider.registerDataRepresentation(forTypeIdentifier: UTType.jpeg.identifier, visibility: .all) { finish in
            DispatchQueue.global().asyncAfter(deadline: .now() + seconds) {
                finish(data, data == nil ? URLError(.notConnectedToInternet) : nil)
            }
            return nil
        }
        return provider
    }

    private func finished(_ box: DraftBox) async throws {
        for _ in 0..<500 where box.importing { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertFalse(box.importing)
    }

    func testPhotosWithoutAFileNameGetNamesOfTheirOwn() async throws {
        let box = DraftBox()
        box.take(PhonePhotoImport.loads([photo(data: picture()), photo("IMG_0007", data: picture()), photo(data: picture())]), for: one)
        try await finished(box)
        let files = try XCTUnwrap(box.attachments[one])
        XCTAssertEqual(files.count, 3)
        XCTAssertEqual(Set(files.map(\.uploadName)).count, 3, "no two have the same name")
        XCTAssertEqual(files[1].name, "IMG_0007.jpg")
        for (file, end) in [(files[0], " 1.jpg"), (files[2], " 2.jpg")] {
            XCTAssertTrue(file.uploadName.hasPrefix("Photo ") && file.uploadName.hasSuffix(end), file.uploadName)
            XCTAssertEqual(file.label, file.uploadName, "VoiceOver tells them apart")
        }
        XCTAssertNil(box.imports(one).notice)
    }

    func testAPhotoAloneIsNamedAfterItsTimeAndABlankNameIsNone() {
        let time = Date(timeIntervalSince1970: 1_700_000_000)
        let first = PhonePhotoImport.names(for: [nil], at: time)[0], later = PhonePhotoImport.names(for: ["  "], at: time + 1)[0]
        XCTAssertNotNil(first.wholeMatch(of: /Photo \d{4}-\d\d-\d\d \d\d-\d\d-\d\d/), first)
        XCTAssertTrue(later.hasPrefix("Photo "), later)
        XCTAssertNotEqual(first, later, "a second visit to the picker")
    }

    func testALivePhotoIsReadAsItsStillPicture() {
        let types = ["com.apple.live-photo-bundle", UTType.quickTimeMovie.identifier, UTType.heic.identifier]
        XCTAssertEqual(PhonePhotoImport.picture(in: types), UTType.heic.identifier)
        XCTAssertNil(PhonePhotoImport.picture(in: [UTType.quickTimeMovie.identifier]))
    }

    func testAPhotoThatCannotBeLoadedIsNamedAndTheOthersAreAttached() async throws {
        let box = DraftBox()
        box.take(PhonePhotoImport.loads([photo("IMG_0001", data: nil), photo("IMG_0002", data: picture())]), for: one)
        try await finished(box)
        XCTAssertEqual(box.attachments[one]?.map(\.name), ["IMG_0002.jpg"])
        XCTAssertEqual(box.imports(one).notice, "“IMG_0001” couldn’t be loaded from Photos. Check your internet connection, then choose it again.")
    }

    func testASlowPhotoHoldsSendAndArrivesInTheConversationItWasChosenIn() async throws {
        let box = DraftBox()
        var photos = PhotoPicking()
        photos.open(one, room: box.room(one), focused: false)
        let pick = try XCTUnwrap(photos.pick)
        XCTAssertTrue(photos.answered(pick))
        XCTAssertFalse(photos.answered(pick), "a second answer of the picker adds nothing")
        box.take(PhonePhotoImport.loads([photo("IMG_0001", data: picture(), after: 0.5)]), for: pick.key)
        XCTAssertTrue(box.imports(one).busy, "Send waits")
        XCTAssertFalse(box.imports(two).busy)
        box.drafts[one] = "Typed meanwhile"
        try await finished(box)
        XCTAssertEqual(box.attachments[one]?.map(\.name), ["IMG_0001.jpg"])
        XCTAssertNil(box.attachments[two])
        XCTAssertEqual(box.drafts[one], "Typed meanwhile")
    }

    func testCancellingChangesNothing() throws {
        let box = DraftBox()
        box.drafts[one] = "Keep these words"
        box.attachments[one] = [DraftAttachment(name: "a.txt", data: Data([1]))]
        box.imports(one).notice = "An earlier message"
        let before = AttachmentNews(box, one)
        var answer: [NSItemProvider]?
        let coordinator = PhotoLibraryPicker.Coordinator { answer = $0 }
        let picker = PHPickerViewController(configuration: PhotoLibraryPicker.configuration(room: 4))
        coordinator.picker(picker, didFinishPicking: [])
        box.take(PhonePhotoImport.loads(try XCTUnwrap(answer)), for: one)
        XCTAssertEqual(box.drafts[one], "Keep these words")
        XCTAssertEqual(AttachmentNews(box, one), before)
        XCTAssertNil(AttachmentNews(box, one).words(after: before), "nothing is said")
    }

    func testTheFocusComesBackOnlyToTheTextBoxThatHadIt() {
        var photos = PhotoPicking()
        photos.open(one, room: 5, focused: false)
        photos.closed(showing: one)
        XCTAssertEqual(photos.refocus, 0, "it had no focus")
        photos.open(one, room: 5, focused: true)
        photos.closed(showing: two)
        XCTAssertEqual(photos.refocus, 0, "another conversation is shown")
        photos.open(one, room: 5, focused: true)
        photos.closed(showing: one)
        XCTAssertEqual(photos.refocus, 1)
    }

    func testTheTextBoxTakesTheFocusAgainWhenAsked() async throws {
        func find(_ view: UIView) -> PhoneDraftEditor.Editor? {
            (view as? PhoneDraftEditor.Editor) ?? view.subviews.lazy.compactMap(find).first
        }
        let state = BoxState()
        state.refocus = 3
        let made = UIWindow(windowScene: try XCTUnwrap(UIApplication.shared.connectedScenes.first as? UIWindowScene))
        made.rootViewController = UIHostingController(rootView: FocusBox(state: state))
        made.makeKeyAndVisible()
        window = made
        try await Task.sleep(for: .milliseconds(400))
        let field = try XCTUnwrap(find(made))
        XCTAssertFalse(field.isFirstResponder, "a new box does not open the keyboard")
        state.refocus += 1
        try await Task.sleep(for: .milliseconds(400))
        XCTAssertTrue(field.isFirstResponder)
        XCTAssertTrue(state.editing)
        XCTAssertEqual(field.text, "Keep these words")
    }

    func testTheLimitCountsFilesAndWaitingPhotosAndSaysSo() async throws {
        let box = DraftBox()
        box.attachments[one] = (1...3).map { DraftAttachment(name: "\($0).txt", data: Data([1])) }
        XCTAssertEqual(box.room(one), 2)
        box.take(PhonePhotoImport.loads([photo("IMG_0001", data: picture(), after: 0.3)]), for: one)
        XCTAssertEqual(box.room(one), 1)
        let before = AttachmentNews(box, one)
        box.take(PhonePhotoImport.loads([photo(data: picture()), photo(data: picture())]), for: one)
        XCTAssertEqual(box.imports(one).items.count, 1, "too many: none is taken")
        XCTAssertEqual(box.imports(one).notice, "Attach up to five files per message.")
        XCTAssertEqual(AttachmentNews(box, one).words(after: before), "Attach up to five files per message.")
        try await finished(box)
        XCTAssertEqual(box.attachments[one]?.count, 4)
        XCTAssertEqual(box.room(two), 5)
    }

    /// Both entries of the attach menu ask this before they open anything.
    func testNoPickerOpensWithFiveFilesAndTheMessageStandsOnce() {
        let box = DraftBox()
        XCTAssertEqual(box.roomToPick(one), 5)
        XCTAssertNil(box.imports(one).notice)
        box.attachments[one] = (1...5).map { DraftAttachment(name: "\($0).txt", data: Data([1])) }
        for _ in 1...2 {
            XCTAssertNil(box.roomToPick(one))
            XCTAssertEqual(box.imports(one).notice, "Attach up to five files per message.")
        }
        XCTAssertEqual(box.attachments[one]?.count, 5)
    }

    func testThePickerOffersPhotosUpToTheRoomLeftAndAsksForNoAccess() {
        let configuration = PhotoLibraryPicker.configuration(room: 2)
        XCTAssertEqual(configuration.selectionLimit, 2)
        XCTAssertEqual(configuration.filter, .images)
        XCTAssertEqual(PhotoLibraryPicker.configuration(room: 0).selectionLimit, 1, "0 would be no limit")
        for name in ["NSPhotoLibraryUsageDescription", "NSPhotoLibraryAddUsageDescription"] {
            XCTAssertNil(Bundle.main.object(forInfoDictionaryKey: name), name)
        }
    }

    func testVoiceOverHearsTheWaitTheResultAndTheFailure() async throws {
        let box = DraftBox()
        let empty = AttachmentNews(box, one)
        box.take(PhonePhotoImport.loads([photo("IMG_0001", data: picture()), photo("IMG_0002", data: nil)]), for: one)
        let waiting = AttachmentNews(box, one)
        XCTAssertEqual(waiting.words(after: empty), "Preparing 2 files. You can send when ready.")
        XCTAssertNil(waiting.words(after: AttachmentNews(box, two)), "a change of conversation is no news")
        try await finished(box)
        let words = try XCTUnwrap(AttachmentNews(box, one).words(after: waiting))
        XCTAssertTrue(words.hasPrefix("1 file attached. “IMG_0002” couldn’t be loaded"), words)
    }
}
