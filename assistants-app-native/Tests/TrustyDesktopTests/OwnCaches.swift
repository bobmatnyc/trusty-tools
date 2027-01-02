import CryptoKit
import XCTest
@testable import TrustyDesktop

/// Why: the cache that the app makes writes a key into the login Keychain and files into the Caches folder
/// of whoever runs the tests (#14631).
/// What: one temporary folder and one key for a test. Every gate of the test shares them, as every session of the
/// app shares them.
/// Test: `OwnCachesTests`.
@MainActor final class OwnCaches {
    let root = URL.temporaryDirectory.appending(path: UUID().uuidString)
    private let key = SymmetricKey(size: .bits256)
    private let keychain = FakeKeychain()
    private var made: [ConversationCache] = []
    private var stores: [ChatStore] = []

    func gate() -> SessionGate {
        let root = self.root, discard = keychain.discardSaved
        let connect = ServiceConnect(storage: { ServiceStorage($0, caches: root, support: root, discardSaved: discard) },
                                     prodOrigin: nil)
        return SessionGate(connect: connect, cache: { [self] in cache(in: $0, identity: $1) })
    }

    /// The cache that the app makes in `storage`, with the key of this test in place of one from the Keychain.
    func cache(in storage: ServiceStorage, identity: String) -> ConversationCache {
        let cache = ConversationCache(identity: identity, root: storage.cacheRoot, key: key, draftRoot: storage.draftRoot,
                                      service: storage.cacheService)
        made.append(cache)
        return cache
    }

    /// The store of a started gate; `remove` waits for its turns.
    func store(of gate: SessionGate) throws -> ChatStore {
        let store = try XCTUnwrap(gate.store)
        stores.append(store)
        return store
    }

    /// Call it after the lock. A turn saves once more as it ends, and that would make the folder again.
    func remove() async {
        for store in stores {
            for _ in 0..<250 where !store.busy.isEmpty { try? await Task.sleep(for: .milliseconds(20)) }
            XCTAssertTrue(store.busy.isEmpty, "a turn never ended")
        }
        // The store saves in tasks of their own; they start before this one, and the caches finish them before this read.
        await Task { @MainActor in () }.value
        for cache in made { _ = await cache.read(ConversationCache.Index.self) }
        try? FileManager.default.removeItem(at: root)
    }
}

@MainActor final class OwnCachesTests: XCTestCase {
    func testAGateOfATestKeepsToItsFolderAndTheFolderGoes() async throws {
        let caches = OwnCaches(), gate = caches.gate()
        defer { gate.lock() }
        gate.start(NativeSession(port: 1, signer: .init(), challenge: "cache", process: Process(),
                                 input: Pipe().fileHandleForWriting), owner: "sample-key")
        let cache = try XCTUnwrap(try caches.store(of: gate).cache)
        XCTAssertEqual(cache.unsentFile, ConversationCache.unsentFile(in: caches.root))
        await cache.save(["Held"], version: 1)
        let rows = await cache.read([String].self)
        XCTAssertEqual(rows, ["Held"])
        XCTAssertTrue(FileManager.default.fileExists(atPath: caches.root.path))
        await caches.remove()
        XCTAssertFalse(FileManager.default.fileExists(atPath: caches.root.path))
    }
}
