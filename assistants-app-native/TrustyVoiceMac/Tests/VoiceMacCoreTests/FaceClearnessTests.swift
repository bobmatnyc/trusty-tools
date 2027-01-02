import Foundation
import Testing
@testable import VoiceMacCore

/// How clear Mini is: the choice of the user, and what counts more than it.
@MainActor struct FaceClearnessTests {
    let rig = Rig()

    @Test func todaysGlassStaysUntilTheUserChooses() {
        #expect(rig.app.clearness == 0.8 && rig.app.isClearnessDefault && rig.store.clearness == nil)
    }

    @Test func aChoiceCountsAtOnceAndAfterARestart() {
        rig.app.chooseClearness(0.45)
        #expect(rig.app.clearness == 0.45 && !rig.app.isClearnessDefault)
        #expect(Rig(store: rig.store).app.clearness == 0.45)
    }

    @Test func resetGivesTheDefaultAndSavesNoValue() {
        rig.app.chooseClearness(0.3)
        rig.app.resetClearness()
        #expect(rig.app.clearness == 0.8 && rig.app.isClearnessDefault && rig.store.clearness == nil)
        #expect(Rig(store: rig.store).app.clearness == 0.8)
    }

    @Test func aBrokenOrForeignValueIsHarmless() {
        for (saved, used) in [(-1.0, 0.2), (0.0, 0.2), (7.0, 0.88), (Double.nan, 0.8), (Double.infinity, 0.8)] {
            let store = FakeStore()
            store.clearness = saved
            #expect(Rig(store: store).app.clearness == used)
            rig.app.chooseClearness(saved)
            #expect(rig.app.clearness == used)
        }
    }

    @Test func theClearnessIsReadBack() throws {
        let name = "FaceClearnessTests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        #expect(DefaultsStore(defaults).clearness == nil)
        DefaultsStore(defaults).clearness = 0.45
        #expect(DefaultsStore(defaults).clearness == 0.45)
        DefaultsStore(defaults).clearness = nil
        #expect(DefaultsStore(defaults).clearness == nil)
        defaults.set("a word", forKey: "clearness")
        #expect(DefaultsStore(defaults).clearness == nil)
    }

    @Test func voiceOverSaysWholePercent() {
        #expect(rig.app.clearnessWords == "80 percent")
        rig.app.chooseClearness(0.4567)
        #expect(rig.app.clearnessWords == "46 percent" && rig.app.clearness == 0.46)
    }

    /// Reduce Transparency before Increase Contrast before the slider.
    @Test func theSettingsOfMacOSWin() {
        for clearness in [0.2, 0.8, 0.88] {
            #expect(FaceGlass.film(clearness, isSolid: false, hasMoreContrast: false) == 1 - clearness)
            #expect(FaceGlass.film(clearness, isSolid: false, hasMoreContrast: true) == 1 - FaceGlass.clearnessWithMoreContrast)
            #expect(FaceGlass.film(clearness, isSolid: true, hasMoreContrast: false) == nil)
            #expect(FaceGlass.film(clearness, isSolid: true, hasMoreContrast: true) == nil)
        }
        #expect(FaceGlass.overrideLine(isSolid: false, hasMoreContrast: false) == nil)
        #expect(FaceGlass.overrideLine(isSolid: true, hasMoreContrast: true)?.contains("Reduce Transparency") == true)
        #expect(FaceGlass.overrideLine(isSolid: false, hasMoreContrast: true)?.contains("Increase Contrast") == true)
    }

    /// It is a look only: a recording goes on, and nothing is folded or opened.
    @Test func aChoiceWhileRecordingChangesNothingElse() async {
        await rig.record()
        let events = rig.log.events
        rig.app.chooseClearness(0.5)
        #expect(rig.app.phase == .recording && rig.app.isFaceOpen && rig.app.isMiniVisible && rig.log.events == events)
        #expect(rig.store.engine == .apple && rig.store.viewMode == .mini && rig.store.shortcut == .optionW)
    }
}
