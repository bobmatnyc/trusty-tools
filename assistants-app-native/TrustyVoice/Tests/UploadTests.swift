import Foundation
import Testing
import UIKit

/// What App Store Connect reads from the built app. A missing part refuses the upload.
struct UploadTests {
    /// The file itself: `Bundle` hides the keys that are for the other device.
    private func plist(_ name: String, _ type: String) throws -> [String: Any] {
        let url = try #require(Bundle.main.url(forResource: name, withExtension: type))
        let content = try PropertyListSerialization.propertyList(from: Data(contentsOf: url), format: nil)
        return try #require(content as? [String: Any])
    }

    @Test func theIconIsThereForBothDevices() throws {
        let info = try plist("Info", "plist")
        for key in ["CFBundleIcons", "CFBundleIcons~ipad"] {
            let icons = try #require(info[key] as? [String: Any], "\(key)")
            let primary = try #require(icons["CFBundlePrimaryIcon"] as? [String: Any], "\(key)")
            #expect(primary["CFBundleIconName"] as? String == "AppIcon", "\(key)")
        }
        #expect(UIImage(named: "AppIcon60x60") != nil)
    }

    @Test func theExportQuestionIsAnswered() throws {
        #expect(try plist("Info", "plist")["ITSAppUsesNonExemptEncryption"] as? Bool == false)
    }

    /// An iPad app that can share the screen needs all four.
    @Test func theIPadHasALaunchScreenAndAllOrientations() throws {
        let info = try plist("Info", "plist")
        #expect(info["UILaunchScreen"] != nil)
        let orientations = try #require(info["UISupportedInterfaceOrientations~ipad"] as? [String])
        #expect(Set(orientations) == ["UIInterfaceOrientationPortrait", "UIInterfaceOrientationPortraitUpsideDown",
                                      "UIInterfaceOrientationLandscapeLeft", "UIInterfaceOrientationLandscapeRight"])
    }

    @Test func thePrivacyManifestNamesTheClockAndTheSettings() throws {
        let manifest = try plist("PrivacyInfo", "xcprivacy")
        #expect(manifest["NSPrivacyTracking"] as? Bool == false)
        let types = try #require(manifest["NSPrivacyAccessedAPITypes"] as? [[String: Any]])
        #expect(types.map { $0["NSPrivacyAccessedAPIType"] as? String }
            == ["NSPrivacyAccessedAPICategorySystemBootTime", "NSPrivacyAccessedAPICategoryUserDefaults"])
        #expect(types.map { $0["NSPrivacyAccessedAPITypeReasons"] as? [String] } == [["35F9.1"], ["CA92.1"]])
    }
}
