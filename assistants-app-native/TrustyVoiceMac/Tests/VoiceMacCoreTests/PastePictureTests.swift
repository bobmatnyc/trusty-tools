import AppKit
import SoundScope
import SwiftUI
import Testing
@testable import VoiceMacCore

/// Why: the look of a paste can be judged without the app, a window or a screen capture.
/// What: brings the real controller on a fake Mac into each state, and draws its band and its word with the drawings of the
/// app into PNG files, in the places of Mini and of Full. A file cannot hold the glass of macOS, so Mini is only its film
/// here; the buttons of its lower half and the notice of a kept text are not drawn. `TRUSTY_VOICE_PICTURES` names the folder.
@MainActor struct PastePictureTests {
    nonisolated static let folder = ProcessInfo.processInfo.environment["TRUSTY_VOICE_PICTURES"]

    private struct Shot {
        let name: String, band: Band, word: String
        var seconds = 0.0, isCalm = false
        /// Drawn by the view of the app for a window that counts as hidden.
        var isHidden = false
        /// In Mini in the place of the band.
        var held: HeldWords?
    }

    @Test(.enabled(if: PastePictureTests.folder != nil)) func theStatesAreDrawnIntoFiles() async throws {
        let path = try #require(Self.folder)
        let folder = URL(filePath: path, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        var files = 0
        for shot in await shots() {
            for scheme in [ColorScheme.dark, .light] {
                let look = scheme == .dark ? "dark" : "light"
                try save(BandPicture(shot: shot, isRound: true, scheme: scheme), scheme, folder, "\(shot.name)-mini-\(look)")
                try save(BandPicture(shot: shot, isRound: false, scheme: scheme), scheme, folder, "\(shot.name)-full-\(look)")
                files += 2
            }
        }
        #expect(files == 44)
    }

    private func shots() async -> [Shot] {
        var shots: [Shot] = []
        let rig = Rig()
        await rig.record()
        shots.append(Shot(name: "1-recording", band: rig.app.band, word: rig.app.statusWord))
        rig.transcriber.hangs = true
        rig.keys.press(13, .option)
        // `seconds` counts from the stop.
        shots.append(Shot(name: "8-stopped-first-picture", band: rig.app.band, word: rig.app.statusWord))
        shots.append(Shot(name: "9-writing-after-1s", band: rig.app.band, word: rig.app.statusWord, seconds: 1))
        shots.append(Shot(name: "11-hidden-window", band: rig.app.band, word: rig.app.statusWord, isHidden: true))
        shots.append(Shot(name: "10-writing-reduce-motion", band: rig.app.calmBand, word: rig.app.statusWord, isCalm: true))
        await rig.wait { rig.transcriber.isFinishing }
        rig.pauses.isHeld = true
        rig.transcriber.releaseFinish()
        await rig.wait { rig.pauses.isWaiting }
        // So long after the key press, which came one second after the stop.
        for (number, seconds) in [(2, 0.05), (3, 0.1), (4, 0.2)] {
            shots.append(Shot(name: "\(number)-pasting-\(Int(seconds * 1_000))ms", band: rig.app.band, word: rig.app.statusWord,
                              seconds: 1 + seconds))
        }
        shots.append(Shot(name: "5-pasting-reduce-motion", band: rig.app.calmBand, word: rig.app.statusWord, isCalm: true))
        rig.pauses.release()
        await rig.app.settle()
        // The app is idle; the band as it is 0.2 seconds after a paste of 0.2 seconds.
        let began = Date(timeIntervalSinceReferenceDate: 0)
        shots.append(Shot(name: "6-idle-last-lines", band: .rolling(PasteRoll(began: began, isPaste: true, ended: began.addingTimeInterval(0.2))),
                          word: rig.app.statusWord, seconds: 0.4))
        let other = Rig()
        await other.record()
        other.mac.focused = 2
        await other.optionW()
        shots.append(Shot(name: "7-kept-text", band: other.app.band, word: other.app.statusWord, held: other.app.heldWords))
        return shots
    }

    private func save(_ view: BandPicture, _ scheme: ColorScheme, _ folder: URL, _ name: String) throws {
        let renderer = ImageRenderer(content: view.environment(\.colorScheme, scheme))
        renderer.scale = 2
        let image = try #require(renderer.cgImage)
        let data = try #require(NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]))
        try data.write(to: folder.appending(path: name + ".png"))
    }

    private struct BandPicture: View {
        let shot: Shot
        let isRound: Bool
        let scheme: ColorScheme

        var body: some View {
            if isRound { mini } else { full }
        }

        private var mini: some View {
            let trace = FaceLayout.trace, words = FaceLayout.words
            return ZStack {
                Circle().fill(.black.opacity(1 - FaceGlass.clearness))
                if let held = shot.held {
                    HeldFace(words: held, isReady: true, isPicture: true)
                } else {
                    band(.dome)
                        .frame(width: trace.width, height: trace.height)
                        .offset(x: trace.midX, y: trace.midY)
                        .frame(width: FacePlace.diameter, height: FacePlace.diameter)
                        .clipShape(Circle().inset(by: FacePlace.diameter / 2 - FaceLayout.traceRadius))
                        .environment(\.colorScheme, .dark)
                    Text(shot.word).font(.caption.weight(.semibold)).foregroundStyle(Color.white)
                        .shadow(color: .black.opacity(FaceGlass.shadow), radius: FaceGlass.shadowRadii.soft)
                        .offset(x: words.midX, y: words.midY)
                }
                Circle().strokeBorder(shot.band == .recording ? Color.red : Color.gray,
                                      lineWidth: shot.band == .recording ? FaceLayout.recordingEdge : 1)
            }
            .frame(width: FacePlace.diameter, height: FacePlace.diameter)
            .padding(12)
            .background(scheme == .dark ? Color(white: 0.13) : Color.white)
        }

        private var full: some View {
            let wave = FullLayout.wave(width: 720), controls = FullLayout.controls(width: 720)
            return VStack(spacing: 0) {
                band(.line).frame(width: wave.width, height: wave.height).padding(.vertical, FullLayout.gap)
                Text(shot.word).font(.callout.weight(.semibold)).foregroundStyle(scheme == .dark ? Color.white : Color.black)
                    .frame(width: controls.width, height: controls.height, alignment: .trailing)
                    .padding(.bottom, FullLayout.bottom)
            }
            .background(Color(white: scheme == .dark ? 0.2 : 0.92))
        }

        @ViewBuilder private func band(_ form: StandingWave.Form) -> some View {
            switch shot.band {
            case .recording:
                ScopeDrawing(picture: Self.voice, form: form, isRecording: true, isCalm: false, date: Self.voice.arrival.addingTimeInterval(0.12))
            case .rolling(let roll) where shot.isHidden: PasteBand(roll: roll, form: form, isVisible: false)
            case .rolling(let roll):
                PasteDrawing(roll: roll, form: form, isCalm: shot.isCalm, date: roll.began.addingTimeInterval(shot.seconds))
            case .idle:
                ScopeDrawing(picture: SoundPicture(), form: form, isRecording: false, isCalm: false)
            }
        }

        /// A steady voice of normal loudness.
        private static let voice = SoundPicture([SoundFrame](repeating: SoundFrame(level: 0.33, low: 0.3, mid: 0.6, high: 0.1), count: 60),
                                                newest: 9, arrival: Date(timeIntervalSinceReferenceDate: 0))
    }
}
