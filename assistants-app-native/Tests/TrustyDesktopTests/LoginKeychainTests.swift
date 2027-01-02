import Foundation
import Security
import XCTest
@testable import TrustyDesktop

/// Why: a test that forgets its stand-in must not delete or write a saved key of whoever runs it (#13499).
/// What: `LoginKeychain` ends the test run before the system is asked, for a key of any name. The first test gives it a
/// stand-in for the system call, so it touches no Keychain. The others search the
/// source of the app, of its local package and of their tests for a call past it; FluidAudio is not searched.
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

    private let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent()

    /// The names in a line that can reach a saved key: the Keychain calls, every `SecKey` function, and the `security`
    /// program. `SecAccessControlCreateWithFlags` (ProdSignIn.swift) is none: it only describes who may use a key.
    private func keychainCalls(in line: String) throws -> [String] {
        if line.drop(while: \.isWhitespace).hasPrefix("//") { return [] }
        let pattern = #"\bSec(Item|Keychain|Key)[A-Z]\w*|[/"]security\b|\bsecurity +[a-z]+-[a-z]+"#
        let found = try NSRegularExpression(pattern: pattern).matches(in: line, range: NSRange(line.startIndex..., in: line))
        return found.compactMap { Range($0.range, in: line).map { String(line[$0]) } }
    }

    /// The calls of `LoginKeychain` itself, and only behind its guard.
    private func isGuarded(_ line: String, in file: String) -> Bool {
        file == "Sources/TrustyDesktop/ConversationCache.swift" && line.contains("guarded(")
    }

    /// Paths from `root`, with subfolders; a linked file or folder counts as the one it names.
    private func swiftFiles(in folder: String) throws -> [String] {
        try FileManager.default.contentsOfDirectory(atPath: root.appending(path: folder).path).flatMap { name -> [String] in
            let path = folder + "/" + name
            var isFolder: ObjCBool = false
            _ = FileManager.default.fileExists(atPath: root.appending(path: path).path, isDirectory: &isFolder)
            if isFolder.boolValue { return try swiftFiles(in: path) }
            return name.hasSuffix(".swift") ? [path] : []
        }
    }

    func testOnlyLoginKeychainCallsTheSystem() throws {
        var guarded: [String] = [], others: [String] = []
        for folder in ["Sources", "Tests", "TrustyVoiceParakeet/Sources", "TrustyVoiceParakeet/Tests"] {
            let files = try swiftFiles(in: folder)
            XCTAssertFalse(files.isEmpty, "no Swift file in \(folder)")
            for file in files {
                let text = try String(contentsOf: root.appending(path: file), encoding: .utf8)
                for (index, line) in text.components(separatedBy: "\n").enumerated() {
                    let calls = try keychainCalls(in: line)
                    if isGuarded(line, in: file) { guarded += calls } else { others += calls.map { "\(file):\(index + 1) \($0)" } }
                }
            }
        }
        XCTAssertEqual(others, [], "use LoginKeychain in the app and FakeKeychain in a test")
        XCTAssertEqual(guarded.sorted(), ["Add", "CopyMatching", "Delete", "Update"].map { "SecItem" + $0 })

        // A target or package at another path would bring files that the folders above do not hold.
        let manifests = try ["Package.swift", "TrustyVoiceParakeet/Package.swift"].map {
            try String(contentsOf: root.appending(path: $0), encoding: .utf8)
        }
        let paths = manifests.joined(separator: "\n").components(separatedBy: "\n").filter { $0.contains("path:") }
        XCTAssertEqual(paths.map { $0.trimmingCharacters(in: .whitespaces) },
                       [#"dependencies: [.package(path: "TrustyVoiceParakeet")],"#], "add the folder to this search")
    }

    /// The mark § keeps the search above from finding these lines; it is taken out before the check.
    func testTheSearchKnowsAKeychainCall() throws {
        for marked in ["let status = Sec§ItemDelete(item as CFDictionary)", "let call = Sec§ItemAdd", "Sec§KeychainItemDelete(item)",
                       "Sec§KeychainAddGenericPassword(nil)", "Sec§KeyCreateRandomKey(attributes, nil)", "Sec§KeyGeneratePair(a, &b, &c)",
                       #"tool.executableURL = URL(fileURLWithPath: "/usr/bin/§security")"#, #"tool.arguments = ["§security", "x"]"#,
                       #"tool.arguments = ["-c", "exec sec§urity delete-generic-password"]"#] {
            let line = marked.replacingOccurrences(of: "§", with: "")
            XCTAssertEqual(try keychainCalls(in: line).count, 1, line)
            XCTAssertFalse(isGuarded(line, in: "Sources/TrustyDesktop/ConversationCache.swift"), line)
            XCTAssertTrue(isGuarded("guarded(item, call: { \(line) })", in: "Sources/TrustyDesktop/ConversationCache.swift"), line)
            XCTAssertFalse(isGuarded("guarded(item, call: { \(line) })", in: "Sources/TrustyDesktop/ServiceTarget.swift"), line)
        }
        for marked in ["if status == errSecItemNotFound { return nil }", "LoginKeychain.delete(item as CFDictionary)",
                     "SecAccessControlCreateWithFlags(nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, [], nil)",
                     "try SecureEnclave.P256.Signing.PrivateKey(accessControl: access)", "// Sec§ItemDelete(item)",
                     #"SettingHeader(title: "Devices and security", scope: .thisMac)"#] {
            let line = marked.replacingOccurrences(of: "§", with: "")
            XCTAssertEqual(try keychainCalls(in: line), [], line)
        }
    }
}
