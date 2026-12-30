import Foundation
import XCTest
#if os(iOS)
@testable import Trusty
#else
@testable import TrustyDesktop
#endif

/// Why: the passkey domain must come only from the `TA_PASSKEY_DOMAIN` build
/// setting, and an empty setting must leave passkeys off.
/// What: reads the committed entitlement, Info.plist and xcconfig files from
/// this checkout, then checks the reader. No network and no real domain.
final class PasskeyDomainTests: XCTestCase {
    private static let setting = "$(TA_PASSKEY_DOMAIN)"
    private static let entitlementKey = "com.apple.developer.associated-domains"

    /// assistants-app-native/, from this file's path.
    private func appRoot() -> URL {
        URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent()
    }

    private func plist(_ path: String) throws -> [String: Any] {
        let data = try Data(contentsOf: appRoot().appendingPathComponent(path))
        let value = try PropertyListSerialization.propertyList(from: data, format: nil)
        return try XCTUnwrap(value as? [String: Any], path)
    }

    func testBothAppEntitlementsAreBuiltFromTheSetting() throws {
        for path in ["iPhone/Trusty.entitlements", "NativeSession/TrustyAssistants.entitlements"] {
            let domains = try plist(path)[Self.entitlementKey] as? [String]
            XCTAssertEqual(domains, ["webcredentials:" + Self.setting], path)
        }
    }

    func testTheAppReadsTheSameSetting() throws {
        XCTAssertEqual(try plist("iPhone/Info.plist")[PasskeyDomain.infoKey] as? String, Self.setting)
        let project = try String(contentsOf: appRoot().appendingPathComponent("project.yml"), encoding: .utf8)
        XCTAssertTrue(project.contains("\(PasskeyDomain.infoKey): \(Self.setting)"))
        XCTAssertTrue(project.contains("CODE_SIGN_ENTITLEMENTS: iPhone/Trusty.entitlements"))
    }

    func testTheCommittedSettingIsEmpty() throws {
        let shared = try String(contentsOf: appRoot().appendingPathComponent("Config/Shared.xcconfig"), encoding: .utf8)
        let lines = shared.split(separator: "\n").filter { $0.hasPrefix("TA_PASSKEY_DOMAIN") }
        XCTAssertEqual(lines.map { $0.trimmingCharacters(in: .whitespaces) }, ["TA_PASSKEY_DOMAIN ="])
    }

    func testEmptyUnexpandedOrMalformedMeansPasskeysOff() {
        let values: [Any?] = [nil, "", Self.setting, "https://passkeys.example.test", "passkeys.example.test/",
                              "Passkeys.Example.Test", "localhost", "-a.example.test", 7]
        XCTAssertNil(PasskeyDomain.relyingParty(info: nil))
        for value in values {
            let info: [String: Any] = value.map { [PasskeyDomain.infoKey: $0] } ?? [:]
            XCTAssertNil(PasskeyDomain.relyingParty(info: info), "\(String(describing: value))")
            XCTAssertNil(PasskeyDomain.webCredentials(info: info), "\(String(describing: value))")
        }
    }

    func testASetDomainNamesTheRelyingParty() {
        let info: [String: Any] = [PasskeyDomain.infoKey: "passkeys.example.test"]
        XCTAssertEqual(PasskeyDomain.relyingParty(info: info), "passkeys.example.test")
        XCTAssertEqual(PasskeyDomain.webCredentials(info: info), "webcredentials:passkeys.example.test")
    }
}
