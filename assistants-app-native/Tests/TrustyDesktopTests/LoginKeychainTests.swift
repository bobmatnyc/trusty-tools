import Foundation
import Security
import XCTest
@testable import TrustyDesktop

/// Why: a test that forgets its stand-in must not delete or write a saved key of whoever runs it (#13499).
/// What: `LoginKeychain` ends the test run before the system is asked, for a key of any name. The first test gives it a
/// stand-in for the system call, so it touches no Keychain. The second one fails if a file calls the system past it.
final class LoginKeychainTests: XCTestCase {
    func testAUnitTestIsStoppedBeforeTheKeychainForDevAndProdNames() {
        XCTAssertTrue(LoginKeychain.inTest)
        let names = ["conversation-cache", "prod.conversation-cache", "prod.device-pairing", "tests.sample"]
        for service in names.map({ LocalIdentifiers.service($0) }) {
            let item: [String: Any] = [kSecClass as String: kSecClassGenericPassword,
                                       kSecAttrService as String: service, kSecAttrAccount as String: "sample"]
            var calls = 0
            var messages: [String] = []
            let status = LoginKeychain.guarded(item as CFDictionary, call: {
                calls += 1
                return errSecSuccess
            }, stop: { messages.append($0) })
            XCTAssertEqual(calls, 0, "\(service): the system was asked")
            XCTAssertNotEqual(status, errSecSuccess, service)
            XCTAssertEqual(messages.count, 1, service)
            XCTAssertTrue(messages.first?.contains(service) == true, "the message names \(service)")
        }
    }

    func testOnlyLoginKeychainCallsTheSystem() throws {
        let tests = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        let sources = tests.deletingLastPathComponent().deletingLastPathComponent().appending(path: "Sources/TrustyDesktop")
        let call = try NSRegularExpression(pattern: #"\bSecItem(CopyMatching|Add|Update|Delete)\b"#)
        var hits: [String: Int] = [:]
        for folder in [sources, tests] {
            for name in try FileManager.default.contentsOfDirectory(atPath: folder.path) where name.hasSuffix(".swift") {
                let text = try String(contentsOf: folder.appending(path: name), encoding: .utf8)
                for line in text.components(separatedBy: "\n") where !line.drop(while: \.isWhitespace).hasPrefix("//") {
                    let found = call.numberOfMatches(in: line, range: NSRange(line.startIndex..., in: line))
                    if found > 0 { hits[name, default: 0] += found }
                }
            }
        }
        XCTAssertEqual(hits, ["ConversationCache.swift": 4], "use LoginKeychain in the app and FakeKeychain in a test")
    }
}
