import FileTranscript
import Foundation
import Testing
@testable import VoiceMacCore

struct FullLayoutTests {
    /// The smallest window, the usual one and a very wide one.
    private let widths: [CGFloat] = [FullLayout.windowWidth, 760, 1200, 2560]

    /// The frame and the line in it: a margin at either of them would leave a gap at the edge of the window.
    @Test func theWaveOfFullReachesBothEdgesOfTheWindow() {
        for width in widths {
            let frame = FullLayout.wave(width: width), margin = CGFloat(StandingWave.sideMargin(.line))
            #expect(frame.minX + margin == 0)
            #expect(frame.maxX - margin == width)
        }
    }

    @Test func noButtonOrWordIsOverTheWaveOfFull() {
        for width in widths {
            let wave = FullLayout.wave(width: width), controls = FullLayout.controls(width: width)
            #expect(!wave.intersects(controls) && controls.minY > wave.maxY)
            #expect(controls.minX >= 12 && controls.maxX <= width - 12)
            #expect(FullLayout.height > controls.maxY)
        }
    }

    /// With a kept text above it, a sound file or the text of a meeting must fit into the smallest and the usual window; its
    /// turns scroll. The heights of rows are estimates for the text sizes of macOS, on the high side.
    @Test(arguments: [FullLayout.windowHeight, 620]) func nothingIsCutBelowAKeptText(window: CGFloat) {
        let room = FullLayout.partHeight(window: window), gap: CGFloat = 12, padding: CGFloat = 32
        let button: CGFloat = 28, twoLines: CGFloat = 32
        #expect(FileTranscriptView.minHeight + padding <= room, "a sound file")
        let back = button + gap, message = twoLines + gap
        #expect(FileTranscriptView.minHeight + padding + back + message <= room, "the text of a meeting")
    }

    /// The engine, Appearance open with its title, and the headline of the last text, between their gaps and two lines.
    @Test func theAppearanceFitsBelowAKeptText() {
        let rows: [CGFloat] = [28, 20 + FullLayout.appearanceHeight, 1, 20], padding: CGFloat = 32
        let used = padding + rows.reduce(0, +) + CGFloat(rows.count) * 10
        #expect(used + 15 <= FullLayout.partHeight(window: FullLayout.windowHeight), "and one line of the text itself")
        #expect(FullLayout.sampleFace + 8 <= FullLayout.appearanceHeight)
    }

    /// The reason, one more line about the field, the text and its buttons.
    @Test func aKeptTextAndItsButtonsAreSeenWithoutScrolling() {
        let rows: [CGFloat] = [15, 30, 64, 28]
        #expect(rows.reduce(0) { $0 + 10 + $1 } <= FullLayout.messagesHeight)
    }

    /// The rows of the longest notice, for a browser, on a page 511 points wide: the title, the notice, the other tabs, the two tracks,
    /// where the sound is and what ends it, and the buttons. Above and below them is the edge of the page.
    private var notice: CGFloat {
        let rows: [CGFloat] = [16, 32, 16, 48, 64, 28], beta: CGFloat = 32
        return rows.reduce(0, +) + CGFloat(rows.count - 1) * 12 + beta
    }
    /// A kept text with a reason of one line, and its buttons.
    private func kept(_ limit: CGFloat) -> CGFloat { 10 + 15 + 10 + FullLayout.keptTextHeight(limit: limit) + 10 + 28 + 10 }

    @Test func theNoticeIsWholeInTheSmallestWindowAndTheKeptTextGivesWay() {
        let window = FullLayout.windowHeight
        for hasMessage in [false, true] {
            let limit = FullLayout.messagesLimit(window: window, isMeetingFirst: true, hasMeetingMessage: hasMessage)
            #expect(FullLayout.height + limit + 1 + notice + (hasMessage ? 44 : 0) <= window)
            #expect(limit >= 40, "the reason and the start of the text are still seen")
        }
        let limit = FullLayout.messagesLimit(window: window, isMeetingFirst: true, hasMeetingMessage: false)
        #expect(FullLayout.keptTextHeight(limit: limit) < 64 && kept(limit) <= limit, "Copy and Discard are seen too")
        // The notice closes.
        let after = FullLayout.messagesLimit(window: window, isMeetingFirst: false, hasMeetingMessage: false)
        #expect(after == FullLayout.messagesHeight && FullLayout.keptTextHeight(limit: after) == 64)
    }

    @Test func inTheUsualWindowTheNoticeAndTheWholeKeptTextFit() {
        let limit = FullLayout.messagesLimit(window: 620, isMeetingFirst: true, hasMeetingMessage: false)
        #expect(FullLayout.height + limit + 1 + notice <= 620)
        #expect(FullLayout.keptTextHeight(limit: limit) == 64 && kept(limit) <= limit)
        #expect(FullLayout.messagesLimit(window: 900, isMeetingFirst: true, hasMeetingMessage: true) == FullLayout.messagesHeight)
    }

    /// 448 is the smallest width of a sound file, and 32 its edges. The letters of the list are 13 points in the usual size, 22 in the
    /// largest one.
    @Test func eachPageHasItsWidthBesideTheList() {
        let pages = [720, 760, 1200].map { FullLayout.pageWidth(window: $0, text: 13) }
        #expect(pages == [543, 583, 1023])
        #expect(FullLayout.windowWidth == 720 && FullLayout.pageWidth(window: 720, text: 22) == 498)
        for text in stride(from: FullLayout.listText.lowerBound, through: FullLayout.listText.upperBound, by: 1) {
            #expect(FullLayout.pageWidth(window: FullLayout.windowWidth, text: text) >= 448 + 32)
        }
    }

    /// So it never scrolls, and no mode is out of sight.
    @Test func theWholeListFitsIntoTheSmallestWindow() {
        let room = FullLayout.windowHeight - FullLayout.height - 1
        #expect(FullLayout.listHeight(text: 13) == 226 && room == 415)
        for text in stride(from: FullLayout.listText.lowerBound, through: FullLayout.listText.upperBound, by: 1) {
            #expect(FullLayout.listHeight(text: text) <= room)
        }
    }

    /// With each size of the letters, in the smallest window and the usual one.
    @Test func theVersionHasItsOwnRoomBelowTheList() {
        for text in stride(from: FullLayout.listText.lowerBound, through: FullLayout.listText.upperBound, by: 1) {
            for window in [FullLayout.windowHeight, 620] {
                let place = FullLayout.version(window: window, text: text)
                #expect(place.minY >= FullLayout.height + 1 + FullLayout.listHeight(text: text), "below the last mode")
                #expect(place.minX >= 0 && place.maxX <= FullLayout.listWidth(text: text) && place.maxY <= window)
            }
        }
        #expect(FullLayout.version(window: 560, text: 13) == CGRect(x: 8, y: 532, width: 160, height: 20))
    }

    /// In Mini the circle cuts the wave; its line keeps its place.
    @Test func theWaveOfMiniKeepsItsMargin() { #expect(StandingWave.sideMargin(.dome) == 4) }
}
