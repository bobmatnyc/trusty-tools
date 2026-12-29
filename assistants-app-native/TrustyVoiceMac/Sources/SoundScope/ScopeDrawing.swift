import SwiftUI
import VoiceMacCore

/// Why: the app and `scope-preview` draw the same picture.
/// What: `StandingWave` at one moment: the whole height that it reaches, ribbons between the swings, a glow, and the
/// line itself on top. Not recording: a thin broken line, so the state does not depend on colour.
/// Test: the pictures of `scope-preview`; the shape is tested in `StandingWaveTests`.
package struct ScopeDrawing: View {
    let picture: SoundPicture
    let form: StandingWave.Form
    let isRecording: Bool
    let isCalm: Bool
    let date: Date
    @Environment(\.colorScheme) private var scheme

    package init(picture: SoundPicture, form: StandingWave.Form, isRecording: Bool, isCalm: Bool, date: Date? = nil) {
        self.picture = picture
        self.form = form
        self.isRecording = isRecording
        self.isCalm = isCalm
        self.date = date ?? picture.arrival
    }

    package var body: some View {
        Canvas { context, size in
            guard isRecording else { return drawIdle(in: context, Geometry(size, form)) }
            draw(in: context, Geometry(size, form))
        }
    }

    private func drawIdle(in context: GraphicsContext, _ geometry: Geometry) {
        let heights = [Double](repeating: 0, count: Geometry.places)
        let path = geometry.path(geometry.points(heights, 0))
        shade(path, in: context)
        context.stroke(path, with: .color(isOnGlass ? .primary : .secondary),
                       style: StrokeStyle(lineWidth: 1, lineCap: .round, dash: [2, 5]))
    }

    private func draw(in context: GraphicsContext, _ geometry: Geometry) {
        let wave = StandingWave(picture, age: date.timeIntervalSince(picture.arrival), isCalm: isCalm)
        let heights = wave.heights(form), glow = wave.glow
        let lines = wave.swings(at: date.timeIntervalSinceReferenceDate).map { geometry.points(heights, $0) }
        let paint = geometry.paint(Gradient(stops: (0...16).map { (index: Int) -> Gradient.Stop in
            let place = Double(index) / 16
            return Gradient.Stop(color: color(wave.color(at: StandingWave.distance(at: place))), location: place)
        }))
        // The height does not swing: it stays as large as the sound.
        let top = geometry.points(heights, 1), bottom = geometry.points(heights, -1)
        var whole = context
        whole.opacity = 0.24
        whole.fill(geometry.ribbon(top, bottom), with: paint, style: FillStyle(eoFill: true))
        for edge in [top, bottom] { stroke(geometry.path(edge), paint, 1, 0.5, in: context) }
        // The ribbons between two swings, the oldest first and faintest.
        for index in lines.indices.dropLast().reversed() {
            var ribbon = context
            ribbon.opacity = 0.34 / Double(index + 1)
            ribbon.fill(geometry.ribbon(lines[index], lines[index + 1]), with: paint, style: FillStyle(eoFill: true))
        }
        for (index, line) in lines.enumerated().reversed() {
            let path = geometry.path(line)
            if index == 0 {
                shade(path, in: context)
                stroke(path, paint, 2 * Geometry.margin, 0.14 + 0.36 * glow, in: context)
                stroke(path, paint, 4, 0.25 + 0.35 * glow, in: context)
            }
            stroke(path, paint, index == 0 ? 2 : 1, 1 / Double(index + 1), in: context)
            if index == 0, scheme == .dark { stroke(path, .color(.white), 0.8, StandingWave.whiteLine + 0.45 * glow, in: context) }
        }
    }

    /// The face of Mini is clear glass, so the line needs its own shadow on a white desktop.
    private var isOnGlass: Bool { form == .dome }

    private func shade(_ path: Path, in context: GraphicsContext) {
        guard isOnGlass else { return }
        for width in FaceGlass.waveShadowWidths { stroke(path, .color(.black), width, FaceGlass.waveShadow, in: context) }
    }

    private func stroke(_ path: Path, _ paint: GraphicsContext.Shading, _ width: CGFloat, _ opacity: Double,
                        in context: GraphicsContext) {
        var layer = context
        layer.opacity = opacity
        layer.stroke(path, with: paint, style: StrokeStyle(lineWidth: width, lineCap: .round, lineJoin: .round))
    }

    /// Darker on a light ground, so that cyan and gold stay readable there.
    private func color(_ color: SIMD3<Double>) -> Color {
        let color = scheme == .dark ? color : color * StandingWave.onLight
        return Color(red: color.x, green: color.y, blue: color.z)
    }
}

/// Where the places of a wave are in a frame of this size. Nothing leaves the frame.
private struct Geometry {
    static let places = 241
    /// Half the width of the widest stroke.
    static let margin: CGFloat = 4

    let size: CGSize
    /// Left and right of the line.
    private let side: CGFloat

    init(_ size: CGSize, _ form: StandingWave.Form) {
        self.size = size
        side = CGFloat(StandingWave.sideMargin(form))
    }

    func points(_ heights: [Double], _ swing: Double) -> [CGPoint] {
        let width = max(size.width - 2 * side, 0), room = max(size.height / 2 - Self.margin, 0)
        return heights.indices.map { (index: Int) -> CGPoint in
            CGPoint(x: side + width * CGFloat(index) / CGFloat(Self.places - 1),
                    y: size.height / 2 - CGFloat(heights[index] * swing) * room)
        }
    }

    func path(_ points: [CGPoint]) -> Path {
        var path = Path()
        path.addLines(points)
        return path
    }

    /// The area between two lines, to fill with the even-odd rule.
    func ribbon(_ first: [CGPoint], _ second: [CGPoint]) -> Path { path(first + second.reversed()) }

    func paint(_ gradient: Gradient) -> GraphicsContext.Shading {
        .linearGradient(gradient, startPoint: .zero, endPoint: CGPoint(x: size.width, y: 0))
    }
}
