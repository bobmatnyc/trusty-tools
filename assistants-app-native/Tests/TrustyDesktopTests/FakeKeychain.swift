import CryptoKit
import Foundation
import Security
import os
@testable import TrustyDesktop

/// Why: a test of the sign-in cap must not delete in the login Keychain of whoever runs it (#13125).
/// What: takes the place of `LoginKeychain.delete` in `discardTranscripts`, which stays the real one. It keeps names in
/// memory and notes each one that it is asked to delete. An item of another class, or with more in it, is noted as
/// "not a cache key".
/// Test: `SignInRecordTests`, `testMacDeletesSavedConversationsWhileLocked`,
/// `testTheCapAlsoDeletesTheOtherServicesConversations`.
final class FakeKeychain: Sendable {
    private struct State: Sendable {
        var asked: [String] = []
        var held: Set<String> = []
    }
    private let state = OSAllocatedUnfairLock(initialState: State())
    private let answer: OSStatus

    init(refuses: Bool = false) { answer = refuses ? errSecInteractionNotAllowed : errSecSuccess }

    /// An account of the Dev service by itself; an account of any other service with the service before it.
    static func name(_ account: String, service: String) -> String {
        service == LocalIdentifiers.service("conversation-cache") ? account : service + " " + account
    }

    /// The names asked for since the last call.
    func take() -> [String] {
        state.withLock { state -> [String] in
            defer { state.asked = [] }
            return state.asked
        }
    }

    func add(_ name: String) { state.withLock { state -> Void in _ = state.held.insert(name) } }
    func holds(_ name: String) -> Bool { state.withLock { $0.held.contains(name) } }

    /// For `SignInRecord`.
    var discardSaved: SignInRecord.Discard {
        return { root, service in
            ConversationCache.discardTranscripts(root: root, service: service, deleteKey: { self.delete($0) })
        }
    }

    private func delete(_ query: CFDictionary) -> OSStatus {
        let item = query as NSDictionary
        let account = item[kSecAttrAccount as String] as? String ?? ""
        let service = item[kSecAttrService as String] as? String ?? ""
        let expected: [String: Any] = [kSecClass as String: kSecClassGenericPassword,
                                       kSecAttrService as String: service,
                                       kSecAttrAccount as String: account]
        let name = item.isEqual(to: expected) ? Self.name(account, service: service) : "not a cache key"
        let deletes = answer == errSecSuccess
        state.withLock { state -> Void in
            state.asked.append(name)
            if deletes { state.held.remove(name) }
        }
        return answer
    }

    /// The Keychain account of an identity's saved conversations, written out here so that a change in the app shows.
    /// Without "/transcripts" it is the account of the drafts key.
    static func transcripts(of identity: String) -> String {
        SHA256.hash(data: Data(("TA-local:47617/" + identity).utf8)).map { String(format: "%02x", $0) }.joined() + "/transcripts"
    }
}
