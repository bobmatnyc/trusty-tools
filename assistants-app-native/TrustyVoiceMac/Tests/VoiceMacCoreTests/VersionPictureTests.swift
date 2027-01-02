import AppKit
import SoundScope
import SwiftUI
import Testing
@testable import VoiceMacCore

/// Why: the version on Mini can be judged without the app, a window or a screen capture.
/// What: draws Mini folded, open while it records, and open with a kept text and its buttons, over a light and a dark text, and looks
/// for the white of the numerals. A file cannot hold the glass of macOS, so the face is only its film. `TRUSTY_VOICE_PICTURES`
/// names the folder of the files; the numerals are looked for without it too.
@MainActor struct VersionPictureTests {
    nonisolated static let folder = ProcessInfo.processInfo.environment["TRUSTY_VOICE_PICTURES"]
    private static let scale: CGFloat = 2

    private struct Shot {
        let name: String
        var isRecording = false
        var held: HeldWords?
        var version = AppVersion(number: "0.1", build: "18")
        var isOpen: Bool { isRecording || held != nil }
    }

    /// The kept text comes from the real controller on a fake Mac.
    private func shots() async throws -> [Shot] {
        let rig = Rig()
        await rig.record()
        rig.mac.focused = 2
        await rig.optionW()
        let words = try #require(rig.app.heldWords)
        return [Shot(name: "folded"), Shot(name: "recording", isRecording: true), Shot(name: "kept-text", held: words)]
    }

    @Test func theNumeralsAreDrawnInOnePlaceFoldedAndOpen() async throws {
        let all = try await shots()
        for isDark in [true, false] {
            let folded = try #require(try numerals(in: render(all[0], isDark)))
            // Seven signs are more than a stray point.
            #expect(folded.width > 25 && folded.height > 5)
            for open in all.dropFirst() {
                let found = try numerals(in: render(open, isDark))
                #expect(found == folded, "\(open.name)")
            }
            let unknown = try numerals(in: render(Shot(name: "unknown", version: AppVersion(number: nil, build: nil)), isDark))
            #expect(unknown == nil, "nothing else is white there")
        }
    }

    @Test(.enabled(if: VersionPictureTests.folder != nil)) func theVersionIsDrawnIntoFiles() async throws {
        let path = try #require(Self.folder)
        let folder = URL(filePath: path, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        for shot in try await shots() {
            for isDark in [true, false] {
                let drawn = try render(shot, isDark), found = try numerals(in: drawn)
                #expect(found != nil)
                let data = try #require(NSBitmapImageRep(cgImage: drawn).representation(using: .png, properties: [:]))
                try data.write(to: folder.appending(path: "version-\(shot.name)-\(isDark ? "dark" : "light").png"))
            }
        }
    }

    private func render(_ shot: Shot, _ isDark: Bool) throws -> CGImage {
        let renderer = ImageRenderer(content: Picture(shot: shot, isDark: isDark))
        renderer.scale = Self.scale
        return try #require(renderer.cgImage)
    }

    /// The frame of all white points in the place of the version, in points from its corner. The film over white is only 80 percent white.
    private func numerals(in image: CGImage) throws -> CGRect? {
        let width = image.width, height = image.height
        var light = [UInt8](repeating: 0, count: width * height)
        let space = try #require(CGColorSpace(name: CGColorSpace.genericGrayGamma2_2))
        let isRead = light.withUnsafeMutableBytes { (bytes: UnsafeMutableRawBufferPointer) -> Bool in
            guard let context = CGContext(data: bytes.baseAddress, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width,
                                          space: space, bitmapInfo: CGImageAlphaInfo.none.rawValue) else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
            return true
        }
        try #require(isRead)
        let place = FaceLayout.version
        let left = width / 2 + Int(place.minX * Self.scale), top = height / 2 + Int(place.minY * Self.scale)
        var frame: CGRect?
        for y in 0..<Int(place.height * Self.scale) {
            for x in 0..<Int(place.width * Self.scale) where light[(top + y) * width + left + x] > 230 {
                let point = CGRect(x: CGFloat(x) / Self.scale, y: CGFloat(y) / Self.scale, width: 1 / Self.scale, height: 1 / Self.scale)
                frame = frame?.union(point) ?? point
            }
        }
        return frame
    }

    private struct Picture: View {
        let shot: Shot
        let isDark: Bool

        var body: some View {
            let trace = FaceLayout.trace, main = FaceLayout.main, place = FaceLayout.version
            ZStack {
                FaceFilm(isRecording: shot.isRecording, isOpen: shot.isOpen, clearness: FaceGlass.clearness)
                if let held = shot.held { HeldFace(words: held, isReady: true, isPicture: true) }
                if shot.isRecording {
                    ScopeDrawing(picture: Self.voice, form: .dome, isRecording: true, isCalm: false, date: Self.voice.arrival.addingTimeInterval(0.12))
                        .frame(width: trace.width, height: trace.height)
                        .offset(x: trace.midX, y: trace.midY)
                        .frame(width: FacePlace.diameter, height: FacePlace.diameter)
                        .clipShape(Circle().inset(by: FacePlace.diameter / 2 - FaceLayout.traceRadius))
                }
                VersionMark(shot.version)
                    .frame(width: place.width, height: place.height)
                    .offset(x: place.midX, y: place.midY)
                Image(systemName: shot.isRecording ? "stop.fill" : "mic.fill").font(.system(size: 25, weight: .semibold))
                    .foregroundStyle(.white)
                    .frame(width: main.width, height: main.height)
                    .background(.white.opacity(FaceGlass.buttonLight), in: .circle)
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

        /// A steady voice of normal loudness.
        private static let voice = SoundPicture([SoundFrame](repeating: SoundFrame(level: 0.33, low: 0.3, mid: 0.6, high: 0.1), count: 60),
                                                newest: 9, arrival: Date(timeIntervalSinceReferenceDate: 0))
    }
}
