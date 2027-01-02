import AppKit
import SoundScope
import SwiftUI
import Testing
@testable import VoiceMacCore

/// The text of the version, its place on Mini, and that Full has it.
@MainActor struct AppVersionTests {
    private let place = FaceLayout.version

    @Test func onlyWhatIsKnownIsShown() {
        let cases: [(number: String?, build: String?, short: String?, spoken: String?, line: String)] = [
            ("0.1", "18", "0.1 (18)", "Version 0.1, build 18", "0.1, build 18"),
            ("0.10", "118", "0.10 (118)", "Version 0.10, build 118", "0.10, build 118"),
            ("0.1", nil, "0.1", "Version 0.1", "0.1"),
            ("0.1", "", "0.1", "Version 0.1", "0.1"),
            (nil, "18", "(18)", "Build 18", "18"),
            ("", "18", "(18)", "Build 18", "18"),
            (nil, nil, nil, nil, ""),
            ("", "", nil, nil, "")
        ]
        for one in cases {
            let version = AppVersion(number: one.number, build: one.build)
            #expect(version.short == one.short)
            #expect(version.spoken == one.spoken)
            #expect(version.line == one.line)
        }
    }

    /// Why the version is hidden in no state: each of them draws elsewhere.
    @Test func noStateNeedsThePlaceOfTheVersion() {
        let others = [FaceLayout.words, FaceLayout.trace, FaceLayout.heldReason, FaceLayout.heldText, FaceLayout.ready, FaceLayout.main]
            + (0..<3).map(FaceLayout.heldButton) + (0..<FaceLayout.smallCount).map(FaceLayout.small)
        for other in others { #expect(!place.intersects(other)) }
        #expect(FaceLayout.heldEnd < place.minY, "below the plate of a kept text")
        #expect(FaceLayout.readyEdge <= place.minY, "below the rim of the cue")
        #expect(place.midX == FaceLayout.main.midX && place.maxY <= FaceLayout.main.minY - 1, "above the button")
    }

    /// Folded, open and between.
    @Test func theRimNeverCutsTheVersion() {
        let middle = FacePlace.diameter / 2, face = CGRect(x: 0, y: 0, width: FacePlace.diameter, height: FacePlace.diameter)
        for step in 0...10 {
            let shape = FaceShape(openness: Double(step) / 10).path(in: face)
            for x in [place.minX, place.maxX] {
                for y in [place.minY, place.maxY] { #expect(shape.contains(CGPoint(x: middle + x, y: middle + y))) }
            }
        }
    }

    /// The app itself cannot be drawn here, so this reads its source. The whole line with its indent counts: as a comment, or inside an
    /// `if` of the face, it is another line.
    @Test func miniShowsTheVersionInEachState() throws {
        let package = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let source = try String(contentsOf: package.appending(path: "Sources/TrustyVoiceMac/MiniView.swift"), encoding: .utf8)
        let lines = source.components(separatedBy: "\n")
        #expect(lines.filter { $0 == "            VersionMark(.running).at(FaceLayout.version)" }.count == 1)
    }

    /// The same for Full: one frame for all modes, and the version of the running app in it, outside of every `if`.
    @Test func fullShowsTheVersionInEachMode() throws {
        let package = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let places = [("TrustyVoiceMac/FullView.swift", "        FullFrame(version: .running, section: app.section, choose: { app.choose($0) }) {"),
                      ("SoundScope/FullFrame.swift", "        .overlay(alignment: .bottomLeading) { WindowVersion(version) }")]
        for (file, line) in places {
            let source = try String(contentsOf: package.appending(path: "Sources/" + file), encoding: .utf8)
            #expect(source.components(separatedBy: "\n").filter { $0 == line }.count == 1, "\(file)")
        }
    }

    /// 10 is the room before the number.
    @Test func aLongNumberHasRoomInFullWithEachSizeOfTheLetters() throws {
        let short = try #require(AppVersion(number: "0.10", build: "118").short)
        for text in stride(from: FullLayout.listText.lowerBound, through: FullLayout.listText.upperBound, by: 1) {
            let font = NSFont.monospacedDigitSystemFont(ofSize: FullLayout.smallText(text: text), weight: .regular)
            let size = NSAttributedString(string: short, attributes: [.font: font]).size(), place = FullLayout.version(window: 560, text: text)
            #expect(10 + size.width <= place.width && size.height <= place.height)
        }
    }

    @Test func aLongNumberHasRoom() throws {
        let short = try #require(AppVersion(number: "0.10", build: "118").short)
        let font = NSFont.monospacedDigitSystemFont(ofSize: FaceLayout.versionSize, weight: .semibold)
        let width = NSAttributedString(string: short, attributes: [.font: font]).size().width
        #expect(width + 2 * FaceLayout.versionPadding <= place.width)
    }
}
