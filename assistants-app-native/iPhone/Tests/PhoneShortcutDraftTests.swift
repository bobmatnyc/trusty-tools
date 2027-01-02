import CryptoKit
import os
import UIKit
import XCTest
@testable import Trusty

/// The unsent message while a shortcut runs (#14459). `restart` is a new start of the app: only the files are left.
@MainActor final class PhoneShortcutDraftTests: XCTestCase {
    private let key = ShortcutMac.key
    private let words = "Zebra words, half a sentence"
    private let secret = SymmetricKey(size: .bits256)
    private var root = URL.temporaryDirectory
    private var jumps: [URL] = []
    private var opens = true
    private var atJump: (() -> Void)?
    private var cache: ConversationCache!
    private var store: ChatStore!
    private var runner: ShortcutRunner!

    override func setUp() async throws {
        root = .temporaryDirectory.appending(path: "draft-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        jumps = []
        opens = true
        atJump = nil
        ShortcutMac.set { $0 = .init() }
        await restart()
        XCTAssertNil(runner.add("Tea timer"))
    }

    override func tearDown() async throws { try? FileManager.default.removeItem(at: root) }

    private func made(_ identity: String = "sample") -> ConversationCache {
        ConversationCache(identity: identity, root: root, key: secret, draftRoot: root)
    }

    private func restart() async {
        cache = made()
        store = await ShortcutMac.store(cache: cache)
        runner = ShortcutRunner(file: root.appending(path: "shortcuts.json"), grace: .milliseconds(20)) { [weak self] in
            self?.jumps.append($0)
            self?.atJump?()
            return self?.opens ?? false
        }
    }

    private var place: URL { ConversationCache.unsentFile(in: root) }
    private var stored: Bool { FileManager.default.fileExists(atPath: place.path) }
    @discardableResult private func tap(unkept: Bool = false) async throws -> String? {
        await runner.start(try XCTUnwrap(store.request("r1", in: key)), of: "r1", in: key, store: store, unkept: unkept)
    }
    private func back(_ way: String) throws -> URL {
        let items = try XCTUnwrap(URLComponents(url: XCTUnwrap(jumps.last), resolvingAgainstBaseURL: false)?.queryItems)
        return try XCTUnwrap(URL(string: XCTUnwrap(items.first { $0.name == "x-" + way }?.value)))
    }

    // MARK: 1. Before the jump

    func testTheTextIsSealedOnTheDeviceBeforeTheJump() async throws {
        var atTheJump: Data?
        atJump = { [weak self] in atTheJump = self.flatMap { try? Data(contentsOf: $0.place) } }
        store.drafts[key] = "Zebra"
        let running = Task { try await tap() }
        for _ in 0..<1000 where !runner.starting { await Task.yield() }
        store.drafts[key] = words // Typed on during the claim.
        let note = try await running.value
        XCTAssertNil(note)
        XCTAssertEqual(jumps.count, 1)
        let bytes = try XCTUnwrap(atTheJump, "there when the jump starts")
        XCTAssertNil(bytes.range(of: Data("Zebra".utf8)), "encrypted")
        let unsent = try await cache.readUnsent()
        XCTAssertEqual(unsent, ConversationCache.Unsent(key: key, text: words))
    }

    // MARK: 2. After the return

    func testTheTextIsBackInItsConversationAfterIOSEndedTheApp() async throws {
        store.drafts[key] = words
        try await tap()
        await restart()
        XCTAssertNil(store.drafts[key], "a new start has nothing in memory")
        await runner.putBack(in: nil)
        XCTAssertTrue(stored, "locked: the copy is the only one")
        await runner.putBack(in: store)
        XCTAssertEqual(store.drafts, [key: words])
        XCTAssertFalse(stored)
        XCTAssertNil(runner.draftNote)
    }

    /// #14811: a dictated "yes" put back after a new start must not go typed. The copy has the format of the
    /// previous app version, key and text only, so the restore cannot know how the words came and marks them spoken.
    func testARestoredDraftGoesSpokenSinceTheCopyKeepsNoMark() async throws {
        store.draftBox.append("yes", to: key)
        XCTAssertEqual(store.draftBox.input(of: key, voice: false), .spoken)
        try await tap()
        await restart()
        await runner.putBack(in: store)
        XCTAssertEqual(store.drafts, [key: "yes"])
        XCTAssertEqual(store.draftBox.input(of: key, voice: false), .spoken, "a new start lost the dictated mark")
    }

    // MARK: 3. No copy stays

    func testTheCopyIsDeletedOnEveryReturn() async throws {
        for ended in [false, true] {
            for way in ["success", "error", "cancel", ""] {
                let name = "\(way), ended: \(ended)"
                ShortcutMac.set { $0 = .init() }
                try? FileManager.default.removeItem(at: root.appending(path: "shortcuts.json"))
                await restart()
                XCTAssertNil(runner.add("Tea timer"))
                store.drafts[key] = words
                try await tap()
                await runner.putBack(in: store)
                XCTAssertTrue(stored, name + ": not yet back")
                if ended { await restart() } else { runner.enteredBackground() }
                if !way.isEmpty { runner.receive(try back(way)) }
                await runner.putBack(in: ended ? store : nil) // In the same process the text is in memory, also while locked.
                XCTAssertFalse(stored, name)
                XCTAssertEqual(store.drafts[key], words, name)
            }
        }
    }

    func testTheCopyIsDeletedWhenShortcutsDoesNotOpen() async throws {
        opens = false
        store.drafts[key] = words
        let note = try await tap()
        XCTAssertEqual(note, ShortcutRunner.missing)
        XCTAssertFalse(stored)
        XCTAssertEqual(store.drafts[key], words)
    }

    // MARK: 4. Text in the composer stays

    func testATextTypedBeforeTheRestoreStandsBelowTheStoredOne() async throws {
        for (typed, want) in [("Newer", words + "\n\nNewer"), (words, words)] {
            ShortcutMac.set { $0 = .init() }
            try? FileManager.default.removeItem(at: root.appending(path: "shortcuts.json"))
            await restart()
            XCTAssertNil(runner.add("Tea timer"))
            store.drafts[key] = words
            try await tap()
            await restart()
            store.drafts[key] = typed
            await runner.putBack(in: store)
            XCTAssertEqual(store.drafts[key], want)
            XCTAssertFalse(stored)
        }
    }

    /// As on an iPad beside Shortcuts: the app never leaves the screen, and iOS may still end it before the run does.
    func testASentEmptiedOrEditedTextLeavesNoCopyDuringTheRun() async throws {
        let changes: [(String, () async -> Void)] = [
            ("sent", { [unowned self] in await store.send(key) }), // Its receipt is lost, so the text is still in the composer.
            ("emptied", { [unowned self] in store.drafts[key] = "" }),
            ("edited", { [unowned self] in store.drafts[key] = "Zebra" }),
        ]
        for (name, change) in changes {
            ShortcutMac.set { $0 = .init() }
            try? FileManager.default.removeItem(at: root.appending(path: "shortcuts.json"))
            await restart()
            XCTAssertNil(runner.add("Tea timer"))
            store.drafts[key] = words
            try await tap()
            store.drafts[ThreadKey(assistant: "sample", thread: "other")] = "Other"
            XCTAssertTrue(stored, name + ": another conversation changes nothing")
            await change()
            XCTAssertNotNil(runner.run, name + ": the run is still open")
            XCTAssertFalse(stored, name)
            await restart()
            await runner.putBack(in: store)
            XCTAssertNil(store.drafts[key], name)
        }
        ShortcutMac.set { $0 = .init() }
        try FileManager.default.removeItem(at: root.appending(path: "shortcuts.json"))
        await restart()
        XCTAssertNil(runner.add("Tea timer"))
        store.drafts[key] = words
        store.draftBox.sends(words, of: key)
        try await tap()
        XCTAssertNotNil(runner.run)
        XCTAssertFalse(stored, "sent just before the run")
    }

    /// The app was not ended, and the owner emptied or sent the text: the copy must not bring it back.
    func testTheCopyDoesNotBringBackATextThatWasSentMeanwhile() async throws {
        store.drafts[key] = words
        try await tap()
        runner.enteredBackground()
        store.drafts[key] = ""
        await runner.putBack(in: store)
        XCTAssertEqual(store.drafts[key], "")
        XCTAssertFalse(stored)
    }

    // MARK: 5. Only text

    func testWithoutTextNothingIsStoredAndFilesNeverAre() async throws {
        let file = DraftAttachment(name: "list.txt", data: Data("file bytes".utf8))
        for text in [nil, "", " \n"] as [String?] {
            store.drafts[key] = text
            store.attachments[key] = [file]
            var there: Bool?
            atJump = { [weak self] in there = self?.stored }
            try await tap()
            XCTAssertEqual(there, false)
            runner.forget()
            ShortcutMac.set { $0 = .init() }
            try FileManager.default.removeItem(at: root.appending(path: "shortcuts.json"))
            await restart()
            XCTAssertNil(runner.add("Tea timer"))
        }
        store.drafts[key] = words
        store.attachments[key] = [file]
        try await tap()
        await restart()
        await runner.putBack(in: store)
        XCTAssertEqual(store.drafts[key], words)
        XCTAssertNil(store.attachments[key])
    }

    // MARK: 6. Failures

    func testAFailedSaveStopsBeforeTheJumpAndTheOwnerDecides() async throws {
        let closed = root.appending(path: "closed")
        try FileManager.default.createDirectory(at: closed, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o500])
        for cache in [ConversationCache(identity: "sample", root: root, key: secret, draftRoot: closed), nil] {
            ShortcutMac.set { $0 = .init() }
            store = await ShortcutMac.store(cache: cache)
            store.drafts[key] = words
            let count = jumps.count
            let note = try await tap()
            XCTAssertEqual(note, ShortcutRunner.unkept)
            XCTAssertEqual(jumps.count, count, "nothing opened")
            XCTAssertNil(runner.run)
            XCTAssertEqual(ShortcutMac.posts("release").count, 1, "the claim is given back")
            XCTAssertEqual(store.drafts[key], words)
        }
        let note = try await tap(unkept: true)
        XCTAssertNil(note)
        XCTAssertEqual(jumps.count, 1, "the owner's second tap")
    }

    func testACopyWithBadContentGoesWithOneLine() async throws {
        store.drafts[key] = words
        try await tap()
        try Data("broken".utf8).write(to: place)
        await restart()
        await runner.putBack(in: store)
        XCTAssertEqual(runner.draftNote, ShortcutRunner.unreadable)
        XCTAssertFalse(stored)
        XCTAssertNil(store.drafts[key])
        store.drafts[key] = "Usable"
        await runner.putBack(in: store)
        XCTAssertEqual(store.drafts[key], "Usable")
    }

    /// A new start with a copy of `words`, and with no open run, so another one can start.
    private func restartWithACopy() async throws {
        store.drafts[key] = words
        try await tap()
        ShortcutMac.set { $0 = .init() }
        try FileManager.default.removeItem(at: root.appending(path: "shortcuts.json"))
        await restart()
        XCTAssertNil(runner.add("Tea timer"))
        XCTAssertTrue(stored)
    }
    private func readable(_ yes: Bool) throws {
        try FileManager.default.setAttributes([.posixPermissions: yes ? 0o600 : 0], ofItemAtPath: place.path)
    }

    private func checkThatTheCopyWaits(_ again: () throws -> Void) async throws {
        await runner.putBack(in: store)
        XCTAssertTrue(stored, "still there")
        XCTAssertEqual(runner.draftNote, ShortcutRunner.notBack)
        XCTAssertNil(store.drafts[key])
        runner.draftNote = nil
        await runner.putBack(in: store)
        XCTAssertNil(runner.draftNote, "said once")
        runner.enteredBackground()
        try again()
        await runner.putBack(in: store)
        XCTAssertEqual(store.drafts[key], words)
        XCTAssertFalse(stored)
        XCTAssertNil(runner.draftNote)
    }

    func testAKeychainThatIsLockedForAMomentKeepsTheCopy() async throws {
        try await restartWithACopy()
        let locked = OSAllocatedUnfairLock(initialState: true)
        let material = secret.withUnsafeBytes { Data($0) }
        store = await ShortcutMac.store(cache: ConversationCache(identity: "sample", root: root, draftRoot: root, readKeychain: { _, result in
            if locked.withLock({ $0 }) { return errSecInteractionNotAllowed }
            result?.pointee = material as CFData
            return errSecSuccess
        }))
        try await checkThatTheCopyWaits { locked.withLock { $0 = false } }
    }

    func testAFileThatCannotBeReadForAMomentKeepsTheCopy() async throws {
        try await restartWithACopy()
        try readable(false)
        try await checkThatTheCopyWaits { try readable(true) }
    }

    func testANewRunNeverReplacesACopyThatWaits() async throws {
        let both = words + "\n\nNewer"
        // It can be read: the run puts it back first, and keeps both.
        try await restartWithACopy()
        store.drafts[key] = "Newer"
        var note = try await tap()
        XCTAssertNil(note)
        XCTAssertEqual(store.drafts[key], both)
        let unsent = try await cache.readUnsent()
        XCTAssertEqual(unsent?.text, both)
        // It cannot: the owner decides about the new text, and the old one waits on.
        ShortcutMac.set { $0 = .init() }
        try FileManager.default.removeItem(at: root.appending(path: "shortcuts.json"))
        await restart()
        XCTAssertNil(runner.add("Tea timer"))
        store.drafts[key] = "Third"
        let before = try Data(contentsOf: place), count = jumps.count
        try readable(false)
        note = try await tap()
        XCTAssertEqual(note, ShortcutRunner.unkept)
        XCTAssertEqual(jumps.count, count)
        note = try await tap(unkept: true)
        XCTAssertNil(note)
        XCTAssertEqual(jumps.count, count + 1)
        try readable(true)
        XCTAssertEqual(try Data(contentsOf: place), before)
        runner.enteredBackground()
        await runner.putBack(in: store)
        XCTAssertEqual(store.drafts[key], both + "\n\nThird")
        XCTAssertFalse(stored)
    }

    // MARK: 6b. Live listening (#14218)

    private func wait(_ ready: () -> Bool) async throws {
        for _ in 0..<800 where !ready() { try await Task.sleep(for: .milliseconds(5)) }
    }

    /// Run is tapped twice while the app hears "call the garage". `want`: the whole copy, and later the message box.
    private func checkARunWhileListening(typed: String?, dialogue: Bool, _ want: String) async throws {
        let microphone = MadeUpMicrophone(), chat = PhoneVoiceChat(voice: PhoneVoice(microphone: microphone))
        store.drafts[key] = typed
        chat.attach(store: store, key: key)
        if dialogue { chat.voice.toggleDialogue() } else { chat.voice.dictate() }
        try await wait { microphone.opened == 1 }
        microphone.hear(1)
        try await wait { chat.voice.listening }
        XCTAssertTrue(chat.voice.listening)
        chat.voice.simulateRecognition(["call the"], mode: dialogue ? .awake : .dictation)
        var atTheJump: PhoneVoice.Mode?
        atJump = { atTheJump = chat.voice.mode }
        let running = Task { try await tap() }
        try await wait { chat.voice.awaitsLastResult }
        let second = try await tap()
        chat.voice.simulateLastResult("call the garage")
        let note = try await running.value
        let unsent = try await cache.readUnsent()
        XCTAssertEqual(unsent, ConversationCache.Unsent(key: key, text: want), "typed and spoken words are in the copy")
        XCTAssertEqual(atTheJump, .off, "nothing listens at the jump")
        XCTAssertNil(note)
        XCTAssertNil(second)
        XCTAssertEqual(jumps.count, 1)
        XCTAssertEqual(ShortcutMac.posts("claim").count, 1)
        // The jump locks the app, and the chat goes from the screen.
        runner.enteredBackground()
        chat.disconnect()
        XCTAssertEqual(store.drafts[key], want, "once each")
        XCTAssertTrue(stored, "the copy outlives the end of the chat")
        XCTAssertFalse(ShortcutMac.state.withLockUnchecked { $0.calls.contains { $0.path.hasSuffix("/chat/turn") } }, "nothing is sent")
        await restart()
        await runner.putBack(in: store)
        XCTAssertEqual(store.drafts[key], want)
    }

    func testARunDuringDictationKeepsTypedAndSpokenWords() async throws {
        try await checkARunWhileListening(typed: "Typed", dialogue: false, "Typed call the garage")
    }

    func testARunDuringDictationKeepsSpokenWordsAlone() async throws {
        try await checkARunWhileListening(typed: nil, dialogue: false, "call the garage")
    }

    func testARunDuringAConversationKeepsItsWordsAndSendsNothing() async throws {
        try await checkARunWhileListening(typed: "Typed", dialogue: true, "Typed call the garage")
    }

    /// The Mac may still refuse the turn; its words would then change the draft and delete the copy.
    func testAConversationTurnWithoutAnAnswerStopsTheRun() async throws {
        ShortcutMac.set { $0.mode = .stuckTurn }
        let chat = PhoneVoiceChat(voice: PhoneVoice(microphone: MadeUpMicrophone()))
        store.drafts[key] = "Typed"
        chat.attach(store: store, key: key)
        chat.voice.simulateRecognition(["call the garage"], mode: .awake)
        chat.voice.simulateTurnEnd()
        try await wait { store.busy.contains(key) }
        let note = try await tap()
        XCTAssertEqual(note, ShortcutRunner.unkept)
        XCTAssertEqual(jumps.count, 0)
        XCTAssertFalse(stored)
        chat.disconnect()
    }

    // MARK: 7. Only for its account (forgetting and pairing: `OfflineUnlockTests`)

    /// The same key on purpose: the account itself must keep the text away.
    func testTheCopyNeverOpensForAnotherAccountOrServer() async throws {
        store.drafts[key] = words
        try await tap()
        await restart()
        store = await ShortcutMac.store(cache: made("another server/another account"))
        await runner.putBack(in: store)
        XCTAssertTrue(store.drafts.isEmpty)
        XCTAssertFalse(stored)
    }

    // MARK: 8. Nowhere else

    func testTheTextIsInNoLinkClipboardDefaultsOrBackup() async throws {
        let clipboard = UIPasteboard.general.changeCount
        store.drafts[key] = words
        try await tap()
        XCTAssertFalse(try XCTUnwrap(jumps.last).absoluteString.contains("Zebra"))
        XCTAssertEqual(UIPasteboard.general.changeCount, clipboard)
        XCTAssertFalse(UserDefaults.standard.dictionaryRepresentation().description.contains("Zebra"))
        let folder = place.deletingLastPathComponent()
        XCTAssertEqual(try folder.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup, true)
        let files = try XCTUnwrap(FileManager.default.enumerator(at: root, includingPropertiesForKeys: nil)).allObjects.compactMap { $0 as? URL }
        for file in files where !file.hasDirectoryPath {
            XCTAssertNil(try Data(contentsOf: file).range(of: Data("Zebra".utf8)), file.lastPathComponent)
        }
        // No log in the code that handles the text; `PhoneShortcutTests` checks the files of the shortcuts.
        let source = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .appending(path: "Sources/TrustyDesktop/ConversationCache.swift")
        let code = try String(contentsOf: source, encoding: .utf8)
        let part = try XCTUnwrap(code.components(separatedBy: "func keepUnsent(").last?.components(separatedBy: "private func file(").first)
        XCTAssertTrue(part.contains("func readUnsent()"))
        // `.simple`: by default `Self.log.debug` is one word and would pass.
        XCTAssertNil(part.firstMatch(of: /\b(log|print|NSLog|os_log|Logger|debugPrint|dump)\b/.wordBoundaryKind(.simple)))
    }
}
