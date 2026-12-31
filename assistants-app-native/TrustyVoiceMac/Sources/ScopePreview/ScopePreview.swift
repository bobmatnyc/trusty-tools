import AppKit
import SoundScope
import SwiftUI
import VoiceMacCore

/// Why: the look can be judged from a picture, without a microphone, a window or a permission.
/// What: scope-preview <folder>. Makes an "ah" from silence to loud, and a hum and an "s" at normal loudness, measures
/// them as the app does, and writes scope-dark.png and scope-light.png, with the head of Full below. Prints the height of each.
/// Not part of the app.
/// Test: scripts/remote-scope-preview.sh
@main struct ScopePreview {
    private struct Failure: Error {}

    @MainActor static func main() throws {
        guard CommandLine.arguments.count == 2 else {
            print("usage: scope-preview <folder>")
            exit(64)
        }
        let folder = URL(filePath: CommandLine.arguments[1], directoryHint: .isDirectory)
        let sounds: [(String, SoundPicture)] = [
            ("Silence", picture(of: hiss, decibels: -200)), ("Room noise", picture(of: hiss, decibels: -50)),
            ("Quiet, -42 dB", picture(of: ah, decibels: -42)), ("Normal, -34 dB", picture(of: ah, decibels: -34)),
            ("Loud, -18 dB", picture(of: ah, decibels: -18)), ("Hum, -34 dB", picture(of: hum, decibels: -34)),
            ("S, -34 dB", picture(of: hiss, decibels: -34))]
        for (name, scheme) in [("scope-dark", ColorScheme.dark), ("scope-light", ColorScheme.light)] {
            let renderer = ImageRenderer(content: Sheet(sounds: sounds, scheme: scheme).environment(\.colorScheme, scheme))
            renderer.scale = 2
            guard let image = renderer.cgImage,
                  let data = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]) else { throw Failure() }
            let file = folder.appending(path: name + ".png")
            try data.write(to: file)
            print("\(file.lastPathComponent): \(image.width) x \(image.height), \(data.count) bytes")
        }
        for (name, picture) in sounds {
            guard let last = picture.frames.last else { throw Failure() }
            let height = StandingWave(picture, age: 0.12, isCalm: false).heights(.dome).map { abs($0) }.max() ?? 0
            print("\(name): height \(Int(height * 100)) %, low \(last.low), middle \(last.mid), high \(last.high)")
        }
    }

    private static let rate = 48_000.0

    private static func hum(_ time: Double) -> Double { sin(2 * .pi * 130 * time) + 0.4 * sin(2 * .pi * 260 * time) }

    /// A voice at 110 Hz with the two resonances of an open "ah".
    private static func ah(_ time: Double) -> Double {
        (1...30).reduce(0.0) { (sum: Double, number: Int) -> Double in
            let frequency = 110.0 * Double(number)
            let first = exp(-pow((frequency - 750) / 180, 2)), second = 0.6 * exp(-pow((frequency - 1200) / 200, 2))
            return sum + (first + second + 0.05) * sin(2 * .pi * frequency * time)
        }
    }

    /// Sixty tones between 4.5 and 7.5 kHz that do not fit together sound like an "s".
    private static func hiss(_ time: Double) -> Double {
        (0..<60).reduce(0.0) { (sum: Double, number: Int) -> Double in
            let place = Double(number * number % 61)
            return sum + sin(2 * .pi * (4500 + 50.3 * Double(number)) * time + place)
        }
    }

    /// One second of sound with a slight rise and fall.
    private static func picture(of sound: (Double) -> Double, decibels: Double) -> SoundPicture {
        let raw = (0..<48_000).map { (index: Int) -> Double in
            let time = Double(index) / rate
            return sound(time) * (0.85 + 0.15 * sin(2 * .pi * 4 * time))
        }
        let mean = (raw.reduce(0) { $0 + $1 * $1 } / Double(raw.count)).squareRoot()
        let scale = pow(10, decibels / 20) / mean
        let samples = raw.map { Float($0 * scale) }
        let frames = samples.withUnsafeBufferPointer { SoundAnalyzer().frames(of: $0, rate: rate) }
        return SoundPicture(frames, newest: 9, arrival: Date(timeIntervalSinceReferenceDate: 0))
    }
}

private struct Sheet: View {
    let sounds: [(String, SoundPicture)]
    let scheme: ColorScheme

    var body: some View {
        VStack(spacing: 24) {
            row(0..<4)
            row(4..<sounds.count)
            full(3, width: 720)
            full(4, width: 1224)
        }
        .padding(24)
        .background(scheme == .dark ? Color(white: 0.13) : Color.white)
    }

    /// The head of Full in a window of this width, on the hardest ground for the wave. Buttons and words are only marked.
    private func full(_ index: Int, width: CGFloat) -> some View {
        let wave = FullLayout.wave(width: width), controls = FullLayout.controls(width: width)
        return VStack(spacing: 0) {
            drawing(sounds[index].1, .line)
                .frame(width: wave.width, height: wave.height)
                .padding(.vertical, FullLayout.gap)
            HStack {
                Circle().fill(.red).frame(width: controls.height, height: controls.height)
                Spacer()
                Text("Full, \(Int(width)) points: \(sounds[index].0)").foregroundStyle(scheme == .dark ? Color.white : Color.black)
            }
            .frame(width: controls.width, height: controls.height)
            .padding(.bottom, FullLayout.bottom)
        }
        .frame(width: width, height: FullLayout.height)
        .background(Color(white: scheme == .dark ? 0.2 : 0.92))
    }

    private func row(_ range: Range<Int>) -> some View {
        HStack(spacing: 24) {
            ForEach(range, id: \.self) { index in
                VStack(spacing: 12) {
                    // The face of Mini while it records. A file cannot hold the glass of macOS: here is only its film over a plain
                    // desktop, white or dark, which is the hardest ground for the wave.
                    ZStack {
                        Circle().fill(.black.opacity(1 - FaceGlass.clearness))
                        drawing(sounds[index].1, .dome)
                            .frame(width: FaceLayout.trace.width, height: FaceLayout.trace.height)
                            .offset(x: FaceLayout.trace.midX, y: FaceLayout.trace.midY)
                            .frame(width: FacePlace.diameter, height: FacePlace.diameter)
                            .clipShape(Circle().inset(by: FacePlace.diameter / 2 - FaceLayout.traceRadius))
                            .environment(\.colorScheme, .dark)
                        Circle().strokeBorder(.red, lineWidth: FaceLayout.recordingEdge)
                    }
                    .frame(width: FacePlace.diameter, height: FacePlace.diameter)
                    drawing(sounds[index].1, .line).frame(width: 264, height: 56)
                    Text(sounds[index].0).foregroundStyle(scheme == .dark ? Color.white : Color.black)
                }
            }
        }
    }

    /// 0.12 s after the last buffer, when the wave shows all of it.
    private func drawing(_ picture: SoundPicture, _ form: StandingWave.Form) -> ScopeDrawing {
        ScopeDrawing(picture: picture, form: form, isRecording: true, isCalm: false, date: picture.arrival.addingTimeInterval(0.12))
    }
}
