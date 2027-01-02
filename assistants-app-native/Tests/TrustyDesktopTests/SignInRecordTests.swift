import CryptoKit
import Foundation
import XCTest
@testable import TrustyDesktop

final class SignInRecordTests: XCTestCase {
    private let time = FakeSignInClock()
    private let root = URL.temporaryDirectory.appending(path: UUID().uuidString)
    private let thread = ThreadKey(assistant: "sample", thread: "t")
    private let secret = SymmetricKey(size: .bits256)
    private let keychain = FakeKeychain()
    private var record: SignInRecord { SignInRecord(clock: time.clock, root: root, discardSaved: keychain.discardSaved) }
    private var cache: ConversationCache { ConversationCache(identity: "sample", root: root, key: secret, draftRoot: root) }

    override func tearDown() { try? FileManager.default.removeItem(at: root) }

    private func save() async { await cache.save(["Held"], thread: thread, version: 1) }
    private func saved() async -> [String]? { await cache.read([String].self, thread: thread) }

    func testSavedConversationsNeedAFreshSignIn() async throws {
        let now = time.clock.wall().timeIntervalSince1970
        let cases: [(name: String, time: String?, kept: Bool)] = [
            ("fresh", String(now), true), ("just inside", String(now - SignInWindow.cap + 1), true),
            ("twelve hours", String(now - SignInWindow.cap), false), ("missing", nil, false),
            ("unreadable", "Held", false), ("not a number", "nan", false), ("future", String(now + 1), false),
        ]
        let file = root.appending(path: "TrustyConversationCache/signed-in")
        for item in cases {
            await save()
            try? FileManager.default.removeItem(at: file)
            if let time = item.time { try Data(time.utf8).write(to: file) }
            record.discardIfStale()
            let rows = await saved()
            XCTAssertEqual(rows != nil, item.kept, item.name)
            XCTAssertEqual(keychain.take(), item.kept ? [] : [FakeKeychain.transcripts(of: "sample")], item.name)
        }
    }

    /// The build before #13125 kept one key for conversations and drafts, as `key` does here, and no sign-in time.
    func testConversationsOfTheOlderBuildAreDeletedOnce() async throws {
        let words = ConversationCache.Unsent(key: thread, text: "Held")
        await save()
        try await cache.keepUnsent(words)
        try await cache.writeWorkspaceDraft(Data("Held".utf8), scope: "sample", revision: 1)
        record.discardIfStale()
        var rows = await saved()
        XCTAssertNil(rows)
        XCTAssertEqual(keychain.take(), [FakeKeychain.transcripts(of: "sample")], "the drafts key stays")
        let unsent = try await cache.readUnsent()
        XCTAssertEqual(unsent, words)
        let draft = try await cache.readWorkspaceDraft("sample")
        XCTAssertEqual(draft, Data("Held".utf8))

        record.signedIn()
        await save()
        record.discardIfStale()
        rows = await saved()
        XCTAssertEqual(rows, ["Held"], "the next start keeps them")
        XCTAssertEqual(keychain.take(), [])
    }

    func testASignInDoesNotHideTheAgeOfOldConversations() async {
        record.signedIn()
        await save()
        time.advance(SignInWindow.cap)
        record.signedIn()
        let rows = await saved()
        XCTAssertNil(rows)
        XCTAssertEqual(keychain.take(), [FakeKeychain.transcripts(of: "sample")])
    }

    func testEveryIdentityLosesItsKeyAndFilesAlsoWhenTheKeychainRefuses() async {
        let refusing = FakeKeychain(refuses: true)
        let other = ConversationCache(identity: "other", root: root, key: secret, draftRoot: root)
        await save()
        await other.save(["Held"], thread: thread, version: 1)
        SignInRecord(clock: time.clock, root: root, discardSaved: refusing.discardSaved).discard()
        XCTAssertEqual(refusing.take().sorted(), ["sample", "other"].map { FakeKeychain.transcripts(of: $0) }.sorted())
        let rows = await saved(), others = await other.read([String].self, thread: thread)
        XCTAssertNil(rows)
        XCTAssertNil(others)
    }
}
