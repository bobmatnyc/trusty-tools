import Testing
@testable import TrustyVoiceKit

/// The choice among installed voices. Which voices a device has, and how they sound, needs a real iPhone.
struct VoiceChoiceTests {
    private func voice(_ name: String, _ quality: AppleVoice.Quality = .standard, language: String = "en-US",
                       maker: String = "com.apple.voice", isSpecial: Bool = false) -> AppleVoice {
        AppleVoice(identifier: "\(maker).\(language).\(name)", name: name, language: language, quality: quality, isSpecial: isSpecial)
    }

    private func best(_ voices: [AppleVoice], for language: String = "en-US", usual: AppleVoice? = nil) -> String? {
        AppleVoice.best(of: voices, language: language, usual: usual?.identifier)?.name
    }

    @Test func thePremiumVoiceComesBeforeTheEnhancedAndTheDefaultOne() {
        let all = [voice("Samantha"), voice("Evan", .enhanced), voice("Zoe", .premium)]
        #expect(best(all) == "Zoe")
        // A voice that was removed is no longer in the list.
        #expect(best(all.dropLast()) == "Evan")
        #expect(best([all[0]]) == "Samantha")
        #expect(best([]) == nil)
    }

    @Test func theOrderOfTheListDoesNotMatter() {
        let all = [voice("Zoe", .premium), voice("Ava", .premium), voice("Evan", .enhanced), voice("Samantha")]
        #expect(best(all) == "Ava")
        #expect(best(all.reversed()) == "Ava")
    }

    @Test func theUsualVoiceWinsAmongEqualsOnly() {
        let ava = voice("Ava", .premium), zoe = voice("Zoe", .premium)
        let fred = voice("Fred"), samantha = voice("Samantha")
        #expect(best([ava, zoe], usual: zoe) == "Zoe")
        #expect(best([fred, samantha], usual: samantha) == "Samantha")
        #expect(best([ava, samantha], usual: samantha) == "Ava")
    }

    @Test func onlyOrdinaryAppleVoicesCount() {
        let others = [voice("Bells", .premium, isSpecial: true), voice("Stranger", .premium, maker: "com.example.voice")]
        #expect(best(others) == nil)
        #expect(best(others, for: "en-CA", usual: others[0]) == nil)
        #expect(best(others + [voice("Samantha")], usual: others[0]) == "Samantha")
    }

    @Test func aVoiceThatVanishesAfterTheListGivesWayToTheNextOne() {
        let all = [voice("Zoe", .premium), voice("Evan", .enhanced), voice("Samantha")]
        func found(_ gone: Int, usual: AppleVoice? = nil) -> String? {
            AppleVoice.first(of: all, language: "en-US", usual: usual) { id in all.dropFirst(gone).first { $0.identifier == id }?.name }
        }
        #expect((0...3).map { found($0) } == ["Zoe", "Evan", "Samantha", nil])
    }

    @Test func theUsualVoiceMustPassTheSameTest() {
        func found(_ usual: AppleVoice) -> String? {
            AppleVoice.first(of: [], language: "en-CA", usual: usual) { $0 == usual.identifier ? usual.name : nil }
        }
        #expect(found(voice("Samantha")) == "Samantha", "also when the list leaves it out")
        #expect(found(voice("Bells", isSpecial: true)) == nil)
        #expect(found(voice("Stranger", maker: "com.example.voice")) == nil)
        #expect(found(voice("Amelie", language: "fr-CA")) == nil)
    }

    // MARK: Regions

    @Test func anotherRegionFillsInWithItsBestVoice() {
        let all = [voice("Samantha"), voice("Daniel", .enhanced, language: "en-GB"), voice("Ava", .premium)]
        #expect(best(all, for: "en-CA", usual: all[0]) == "Ava")
        #expect(best(all.dropLast(), for: "en-CA", usual: all[0]) == "Daniel")
        #expect(best([all[0]], for: "en-CA") == "Samantha")
    }

    @Test func theRegionOfTheUsualVoiceWinsAmongEqualsOnly() {
        let samantha = voice("Samantha"), zoe = voice("Zoe", .premium), lee = voice("Lee", .premium, language: "en-AU")
        #expect(best([zoe, lee, samantha], for: "en-CA", usual: samantha) == "Zoe")
        #expect(best([samantha, lee, zoe], for: "en-CA", usual: samantha) == "Zoe")
        #expect(best([zoe, lee, samantha], for: "en-CA") == "Lee", "the first identifier")
        #expect(best([lee, samantha], for: "en-CA", usual: samantha) == "Lee")
    }

    @Test func theOwnRegionWinsOverABetterVoiceElsewhere() {
        #expect(best([voice("Daniel", .premium, language: "en-GB"), voice("Samantha")]) == "Samantha")
        // A part of the country has an accent of its own.
        let fiona = voice("Fiona", .enhanced, language: "en-GB-u-sd-gbsct")
        #expect(best([fiona, voice("Daniel", language: "en-GB")], for: "en-GB") == "Daniel")
    }

    @Test(arguments: [("zh-CN", "zh-TW"), ("zh-TW", "zh-CN"), ("zh-TW", "zh-HK"), ("zh-HK", "zh-TW"),
                      ("sr-Cyrl-RS", "sr-Latn-RS"), ("en-US", "fr-FR")])
    func aLanguageNeverStandsInForAnother(wanted: String, other: String) {
        #expect(best([voice("Other", .premium, language: other)], for: wanted) == nil)
    }

    @Test func aTagWithItsScriptFindsTheRegion() {
        let all = [voice("Meijia", .premium, language: "zh-TW"), voice("Tingting", language: "zh-CN")]
        #expect(best(all, for: "zh-Hans-CN") == "Tingting")
    }
}
