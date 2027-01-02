import CryptoKit
import Foundation
import Security
import os
@testable import TrustyDesktop

/// Why: a test of the sign-in cap must not delete in the login Keychain of whoever runs it (#13125).
/// What: takes the place of `SecItemDelete` in `discardTranscripts`, which stays the real one. It notes each account
/// asked for and deletes nothing. An item of another class or service, or with more in it, is noted as "not a cache key".
/// Test: `SignInRecordTests`, `testMacDeletesSavedConversationsWhileLocked`.
final class FakeKeychain: Sendable {
    private let asked = OSAllocatedUnfairLock<[String]>(initialState: [])
    private let answer: OSStatus

    init(refuses: Bool = false) { answer = refuses ? errSecInteractionNotAllowed : errSecSuccess }

    /// The accounts asked for since the last call.
    func take() -> [String] {
        asked.withLock { accounts in
            defer { accounts = [] }
            return accounts
        }
    }

    /// For `SignInRecord`.
    var discardSaved: SignInRecord.Discard {
        return { root, service in
            ConversationCache.discardTranscripts(root: root, service: service, deleteKey: { self.delete($0) })
        }
    }

    private func delete(_ query: CFDictionary) -> OSStatus {
        let item = query as NSDictionary
        let account = item[kSecAttrAccount as String] as? String ?? ""
        let expected: [String: Any] = [kSecClass as String: kSecClassGenericPassword,
                                       kSecAttrService as String: LocalIdentifiers.service("conversation-cache"),
                                       kSecAttrAccount as String: account]
        let name = item.isEqual(to: expected) ? account : "not a cache key"
        asked.withLock { $0.append(name) }
        return answer
    }

    /// The Keychain account of an identity's saved conversations, written out here so that a change in the app shows.
    /// Without "/transcripts" it is the account of the drafts key.
    static func transcripts(of identity: String) -> String {
        SHA256.hash(data: Data(("TA-local:47617/" + identity).utf8)).map { String(format: "%02x", $0) }.joined() + "/transcripts"
    }
}
