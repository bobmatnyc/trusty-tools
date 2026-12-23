import XCTest
@testable import TrustyDesktop

final class LocalIdentifiersTests: XCTestCase {
    func testConfiguredPrefixesNameTheIdentifiers() {
        let info: [String: Any] = ["TAAppIDPrefix": "org.example.app", "TAServiceIDPrefix": "org.example.svc"]
        XCTAssertEqual(LocalIdentifiers.app("attachment", info: info), "org.example.app.attachment")
        XCTAssertEqual(LocalIdentifiers.service("conversation-cache", info: info), "org.example.svc.conversation-cache")
    }

    func testAbsentEmptyOrUnexpandedKeysUseTheNeutralPrefix() {
        for info: [String: Any]? in [nil, [:], ["TAServiceIDPrefix": ""], ["TAServiceIDPrefix": "$(TA_SERVICE_ID_PREFIX)"]] {
            XCTAssertEqual(LocalIdentifiers.service("mobile-pairing", info: info), "io.trusty.assistants.mobile-pairing")
        }
    }
}
