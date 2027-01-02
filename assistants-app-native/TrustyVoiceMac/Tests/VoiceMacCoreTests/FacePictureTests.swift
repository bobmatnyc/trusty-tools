import AppKit
import SoundScope
import SwiftUI
import Testing
@testable import VoiceMacCore

/// Why: the look of the face can be judged without the app, a window or a screen capture.
/// What: Mini folded and while it records, from the darkest to the clearest glass, over a light and a dark text. A file
/// cannot hold the glass of macOS, so this is only its film and its edge. `TRUSTY_VOICE_PICTURES` names the folder.
@MainActor struct FacePictureTests {
    nonisolated static let folder = ProcessInfo.processInfo.environment["TRUSTY_VOICE_PICTURES"]

    @Test(.enabled(if: FacePictureTests.folder != nil)) func theFacesAreDrawnIntoFiles() throws {
        let path = try #require(Self.folder)
        let folder = URL(filePath: path, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        for scheme in [ColorScheme.dark, .light] {
            for (name, isReady) in [("clearness", false), ("ready", true)] {
                let renderer = ImageRenderer(content: Faces(isDark: scheme == .dark, isReady: isReady))
                renderer.scale = 2
                let image = try #require(renderer.cgImage)
                let data = try #require(NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]))
                try data.write(to: folder.appending(path: "\(name)-mini-\(scheme == .dark ? "dark" : "light").png"))
            }
        }
    }

    private struct Faces: View {
        let isDark: Bool
        /// The folded faces with the cue "Ready to dictate".
        let isReady: Bool

        var body: some View {
            HStack(spacing: 16) {
                ForEach([FaceGlass.clearnessRange.lowerBound, 0.5, FaceGlass.clearness, FaceGlass.clearnessRange.upperBound], id: \.self) { clearness in
                    VStack(spacing: 8) {
                        face(clearness, isRecording: true)
                        face(clearness, isRecording: false).frame(height: FacePlace.diameter / 2, alignment: .bottom)
                        Text("\(Int((clearness * 100).rounded())) %").foregroundStyle(isDark ? Color.white : Color.black)
                    }
                }
            }
            .padding(16)
            .background {
                ZStack {
                    Color(white: isDark ? 0.1 : 1)
                    VStack(spacing: 14) { ForEach(0..<30, id: \.self) { _ in Color(white: isDark ? 0.75 : 0.35).frame(height: 4) } }
                }
            }
            .clipped()
        }

        private func face(_ clearness: Double, isRecording: Bool) -> some View {
            let trace = FaceLayout.trace, main = FaceLayout.main
            return ZStack {
                FaceFilm(isRecording: isRecording, isOpen: isRecording, clearness: clearness, isReady: isReady && !isRecording)
                if isRecording {
                    ScopeDrawing(picture: Self.voice, form: .dome, isRecording: true, isCalm: false, date: Self.voice.arrival.addingTimeInterval(0.12))
                        .frame(width: trace.width, height: trace.height)
                        .offset(x: trace.midX, y: trace.midY)
                        .frame(width: FacePlace.diameter, height: FacePlace.diameter)
                        .clipShape(Circle().inset(by: FacePlace.diameter / 2 - FaceLayout.traceRadius))
                }
                if isReady, !isRecording { ReadyCaret().offset(x: FaceLayout.ready.midX, y: FaceLayout.ready.midY) }
                Image(systemName: isRecording ? "stop.fill" : "mic.fill").font(.system(size: 25, weight: .semibold))
                    .foregroundStyle(.white)
                    .shadow(color: .black.opacity(FaceGlass.shadow), radius: FaceGlass.shadowRadii.soft)
                    .offset(x: main.midX, y: main.midY)
            }
            .frame(width: FacePlace.diameter, height: FacePlace.diameter)
            .environment(\.colorScheme, .dark)
        }

        /// A steady voice of normal loudness.
        private static let voice = SoundPicture([SoundFrame](repeating: SoundFrame(level: 0.33, low: 0.3, mid: 0.6, high: 0.1), count: 60),
                                                newest: 9, arrival: Date(timeIntervalSinceReferenceDate: 0))
    }
}
