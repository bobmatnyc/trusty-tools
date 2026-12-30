import Foundation
import Observation
import Testing
@testable import VoiceMacCore

/// The lines of a paste: when they are there, and how they come and go. `PasteTubeTests` has their form.
@MainActor struct PasteBandTests {
    let rig = Rig()

    /// True once something happened, even for a moment that no test sees.
    private final class Flag: @unchecked Sendable { var isSet = false }

    /// Set when the app begins to say "Pasting", which only this call does.
    private func watchForPaste() -> Flag {
        let flag = Flag(), begin = rig.app.insertion.pressed
        rig.app.insertion.pressed = {
            flag.isSet = true
            begin()
        }
        return flag
    }

    private func watchForLines() -> Flag {
        let flag = Flag(), app = rig.app
        withObservationTracking { _ = app.pasteRoll } onChange: { flag.isSet = true }
        return flag
    }

    /// Stops, and returns while the app waits for the text to arrive.
    private func pasteAndWait() async {
        rig.pauses.isHeld = true
        rig.keys.press(13, .option)
        await rig.wait { rig.pauses.isWaiting }
    }

    @Test func theWordPastingRunsFromTheKeyPressToTheEnd() async {
        await rig.record()
        #expect(rig.app.band == .recording)
        var isEarly = true
        rig.mac.whenPressed = { [rig] in isEarly = rig.app.isPasting }
        await pasteAndWait()
        #expect(!isEarly && rig.mac.presses == 1)
        #expect(rig.app.calmBand == rig.app.band)
        #expect(rig.app.isPasting && rig.app.phase == .inserting && rig.app.statusWord == "Pasting")
        #expect(rig.app.band != .recording && rig.app.band != .idle && rig.app.pasteRoll?.label == "Pasting")
        rig.pauses.release()
        await rig.app.settle()
        #expect(!rig.app.isPasting && rig.app.phase == .idle && rig.app.band == .idle)
    }

    /// Goes on to the next pause and stays there.
    private func step() async {
        rig.pauses.release()
        rig.pauses.isHeld = true
        await rig.wait { rig.pauses.isWaiting }
    }

    /// The text arrived, and the last lines are there.
    private func pasteUntilTheLastLines() async {
        await rig.record()
        await pasteAndWait()
        await step()
        #expect(rig.app.isPasting, "the clipboard has to wait for the app")
        await step()
    }

    @Test func theLastLinesRiseOutOfAnIdleApp() async {
        await pasteUntilTheLastLines()
        #expect(rig.app.phase == .idle && rig.app.mainButton == .start && rig.app.statusWord == "Ready")
        #expect(!rig.app.isPasting && rig.app.pasteRoll?.ended != nil)
        #expect(rig.app.band != .idle && rig.app.calmBand == .idle)
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.pasteRoll == nil && rig.app.band == .idle)
    }

    @Test func aNewRecordingEndsTheLastLinesAtOnce() async {
        await pasteUntilTheLastLines()
        rig.keys.press(13, .option)
        #expect(rig.app.phase == .starting && rig.app.pasteRoll == nil && rig.app.band == .idle)
        // The end of the old lines says nothing about newer ones.
        let newer = PasteRoll(began: .distantPast, ended: .distantPast)
        rig.app.pasteRoll = newer
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.pasteRoll == newer && rig.app.phase == .recording)
    }

    /// The lines turn already, but the word does not say that a paste runs.
    @Test func aLongLookBeforeThePasteSaysWriting() async {
        await rig.record()
        let flag = watchForPaste()
        rig.mac.emptyLooks = 1_000
        await pasteAndWait()
        #expect(rig.app.phase == .inserting && rig.app.band != .idle && rig.app.statusWord == "Writing" && !rig.app.isPasting)
        #expect(rig.app.pasteRoll?.label == "Writing")
        #expect(!flag.isSet && rig.mac.presses == 0)
        rig.mac.emptyLooks = 0
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.phase == .idle && flag.isSet)
    }

    @Test func theInsertButtonShowsThemToo() async {
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        #expect(rig.app.phase == .held("secret words", .focusMoved) && rig.app.band == .idle)
        rig.pauses.isHeld = true
        rig.app.insertHeldText()
        #expect(rig.app.phase == .inserting && rig.app.band == .idle && rig.app.statusWord == "Inserting", "no recording has ended")
        rig.mac.whenPressed = { [rig] in #expect(rig.app.pasteRoll == nil, "not before macOS took the key press") }
        let before = Date.now
        await rig.wait { rig.pauses.isWaiting }
        #expect(rig.app.isPasting && (rig.app.pasteRoll?.began ?? .distantPast) >= before)
        // `theWholeTubeIsThereFromTheFirstMoment` says what is seen then.
        rig.pauses.release()
        await rig.app.settle()
        #expect(!rig.app.isPasting && rig.app.phase == .idle)
    }

    @Test func aPasteThatNobodyConfirmsEndsWithTheKeptText() async {
        rig.mac.ignoresPaste = true
        await rig.record()
        await pasteAndWait()
        #expect(rig.app.isPasting)
        rig.pauses.release()
        await rig.app.settle()
        #expect(rig.app.phase == .held("secret words", .unconfirmed) && rig.app.band == .idle)
        #expect(rig.app.pasteEnd == nil, "no last lines, which would look like a success")
    }

    @Test(arguments: [Reason.focusMoved, .noField, .secureField, .accessibilityMissing, .clipboardUnreadable, .pasteFailed, .stoppedEarly])
    func withoutAPasteTheLinesEndAtOnceAndNothingSaysPasting(reason: Reason) async {
        if reason == .noField { rig.mac.focused = nil }
        await rig.record()
        let flag = watchForPaste()
        switch reason {
        case .focusMoved: rig.mac.focused = 2
        case .secureField: rig.mac.fields[1]?.isSecure = true
        case .accessibilityMissing: rig.permissions.accessibility = false
        case .clipboardUnreadable: rig.mac.isReadable = false
        case .pasteFailed: rig.mac.acceptsKey = false
        case .stoppedEarly: rig.app.interrupt()
        default: break
        }
        if reason == .stoppedEarly { await rig.app.settle() } else { await rig.optionW() }
        #expect(rig.app.phase == .held("secret words", reason))
        #expect(!flag.isSet && rig.app.pasteRoll == nil && rig.app.band == .idle && rig.app.calmBand == .idle)
        #expect(rig.app.pasteEnd == nil, "no last lines, which would look like a success")
    }

    @Test func aCopyShowsNoLines() async {
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        let flag = watchForLines()
        rig.app.copyHeldText()
        rig.app.copyLastText()
        #expect(rig.mac.clipboardText == "secret words" && !flag.isSet && rig.app.band == .idle)
    }

    @Test(arguments: ["mini", "full", "closed", "in the Dock"]) func oneViewSaysIt(view: String) async {
        if view == "full" || view == "in the Dock" { rig.app.switchView(to: .full) }
        if view == "closed" { rig.app.closeView() }
        if view == "in the Dock" { rig.app.setFullAway(true) }
        await rig.record()
        #expect(!rig.app.announcesPaste(isRound: true) && !rig.app.announcesPaste(isRound: false))
        await pasteAndWait()
        #expect(rig.app.announcesPaste(isRound: true) == (view != "full"))
        #expect(rig.app.announcesPaste(isRound: false) == (view == "full"))
        rig.pauses.release()
        await rig.app.settle()
        #expect(!rig.app.announcesPaste(isRound: true) && !rig.app.announcesPaste(isRound: false))
    }

    // MARK: The lines

    /// Three seconds in small steps: many times through the loop.
    private let times = (0...1_440).map { Double($0) / 480 }

    @Test func theLinesOnlyRise() {
        var last: [Int: Double] = [:]
        for time in times {
            for line in PasteLines.lines(at: time) {
                if let before = last[line.id] { #expect(line.height > before) }
                #expect((0...1).contains(line.height) && (0...1).contains(line.opacity))
                last[line.id] = line.height
            }
        }
        #expect(last.count > PasteLines.count * 3)
    }

    @Test func noLineJumpsInOrOut() {
        var before: [Int: PasteLines.Line] = [:]
        for time in times {
            let now = Dictionary(uniqueKeysWithValues: PasteLines.lines(at: time).map { ($0.id, $0) })
            for line in now.values where before[line.id] == nil && time > 0 { #expect(line.height < 0.01 && line.opacity < 0.01) }
            for line in before.values where now[line.id] == nil { #expect(line.height > 0.99 && line.opacity < 0.01) }
            for line in now.values {
                if let old = before[line.id] { #expect(abs(line.opacity - old.opacity) < 0.03) }
            }
            before = now
        }
    }

    @Test func sevenOrEightLinesAreSeenAtEachMoment() {
        for time in times {
            let seen = PasteLines.lines(at: time).filter { $0.opacity > 0.1 }
            #expect((7...8).contains(seen.count))
        }
    }

    @Test(arguments: [0.2, 0.33, 5]) func afterTheEndNoLineComesAndAllFade(end: Double) {
        let atTheEnd = PasteLines.lines(at: end)
        #expect(PasteLines.lines(at: end, endedAt: end) == atTheEnd, "no jump")
        var before = atTheEnd
        for step in 1...60 {
            let time = end + Double(step) / 120
            let now = PasteLines.lines(at: time, endedAt: end), running = PasteLines.lines(at: time)
            for line in now {
                let old = before.first { $0.id == line.id }
                #expect(old != nil, "it was there at the end")
                #expect(line.height > (old?.height ?? 1), "it rises")
                let whole = running.first { $0.id == line.id }?.opacity ?? 0
                #expect(line.opacity <= whole)
            }
            before = now
        }
        let left = PasteLines.lines(at: end + PasteLines.tail, endedAt: end).map(\.opacity).max() ?? 0
        #expect(left < 1e-6)
    }

    @Test func badTimesAreHarmless() {
        for time in [-1, .nan, .infinity, -.infinity, 1e300] { #expect(PasteLines.lines(at: time).count <= PasteLines.count + 1) }
        #expect(PasteLines.lines(at: -1) == PasteLines.lines(at: 0))
    }
}
