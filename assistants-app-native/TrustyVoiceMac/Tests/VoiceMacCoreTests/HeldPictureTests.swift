import AppKit
import LocalSpeech
import SoundScope
import SwiftUI
import Testing
@testable import VoiceMacCore

/// Why: the look of a kept text in Mini can be judged without the app, a window or a screen capture.
/// What: brings the real controller on a fake Mac into six states and draws the open Mini with the view of the app over a light and
/// a dark text. A file cannot hold the glass of macOS nor a scroll view, so the face is only its film, and of a long text the first two
/// lines are drawn. `TRUSTY_VOICE_PICTURES` names the folder.
@MainActor struct HeldPictureTests {
    nonisolated static let folder = ProcessInfo.processInfo.environment["TRUSTY_VOICE_PICTURES"]

    private struct Shot {
        let name: String, words: HeldWords
        var isReady = true, wasEarly = false
    }

    @Test(.enabled(if: HeldPictureTests.folder != nil)) func theKeptTextsAreDrawnIntoFiles() async throws {
        let path = try #require(Self.folder)
        let folder = URL(filePath: path, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        var files = 0
        for shot in try await shots() {
            for isDark in [true, false] {
                let renderer = ImageRenderer(content: Picture(shot: shot, isDark: isDark).environment(\.colorScheme, isDark ? .dark : .light))
                renderer.scale = 2
                let image = try #require(renderer.cgImage)
                let data = try #require(NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]))
                try data.write(to: folder.appending(path: "held-\(shot.name)-\(isDark ? "dark" : "light").png"))
                files += 1
            }
        }
        #expect(files == 12)
    }

    private static let sample = "Please send the sample."

    private func shots() async throws -> [Shot] {
        let long = "This is a long sample text. It has more words than two short lines can hold, so the rest of it has to be scrolled."
        let moved = try await words(endIn: 2)
        return [
            Shot(name: "1-too-quiet", words: try await words(doubts: [.quietRecording])),
            Shot(name: "2-moved", words: moved),
            Shot(name: "3-not-confirmed", words: try await words { $0.mac.ignoresPaste = true }),
            Shot(name: "4-hidden", words: try await words { $0.mac.fields[1]?.isSecure = true }),
            Shot(name: "5-long-text", words: try await words(long, endIn: 2)),
            Shot(name: "6-early-click", words: moved, isReady: false, wasEarly: true)
        ]
    }

    private func words(_ text: String = HeldPictureTests.sample, doubts: Set<Doubt> = [], endIn field: Int = 1,
                       prepare: (Rig) -> Void = { _ in }) async throws -> HeldWords {
        let rig = Rig()
        prepare(rig)
        rig.transcriber.transcript = Transcript(text: text, isComplete: true, isUncertain: !doubts.isEmpty, doubts: doubts)
        await rig.record()
        rig.mac.focused = field
        await rig.optionW()
        return try #require(rig.app.heldWords)
    }

    private struct Picture: View {
        let shot: Shot
        let isDark: Bool

        var body: some View {
            let main = FaceLayout.main
            ZStack {
                FaceFilm(isRecording: false, isOpen: true, clearness: FaceGlass.clearness)
                HeldFace(words: shot.words, isReady: shot.isReady, wasEarly: shot.wasEarly, isPicture: true)
                Image(systemName: "mic.fill").font(.system(size: 25, weight: .semibold)).foregroundStyle(.white)
                    .shadow(color: .black.opacity(FaceGlass.shadow), radius: FaceGlass.shadowRadii.soft)
                    .offset(x: main.midX, y: main.midY)
            }
            .frame(width: FacePlace.diameter, height: FacePlace.diameter)
            .environment(\.colorScheme, .dark)
            .padding(16)
            .background {
                ZStack {
                    Color(white: isDark ? 0.1 : 1)
                    VStack(spacing: 14) { ForEach(0..<18, id: \.self) { _ in Color(white: isDark ? 0.75 : 0.35).frame(height: 4) } }
                }
            }
            .clipped()
        }
    }
}
