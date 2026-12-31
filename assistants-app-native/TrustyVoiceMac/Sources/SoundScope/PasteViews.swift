import SwiftUI
import VoiceMacCore

/// Why: the writing and the paste are seen in the place of the wave.
/// What: the turning tube of lines, at most 60 pictures a second and only in a window that can be seen. With Reduce Motion the lines
/// stand still. The view stays from the end of the recording until the last lines of the paste rise out, so nothing starts again.
/// Test: by hand on a Mac, and `PastePictureTests`; the lines are tested in `PasteBandTests`.
public struct PasteBand: View {
    private let roll: PasteRoll
    private let form: StandingWave.Form
    private let isVisible: Bool
    @Environment(\.accessibilityReduceMotion) private var isCalm

    public init(roll: PasteRoll, form: StandingWave.Form, isVisible: Bool) {
        self.roll = roll
        self.form = form
        self.isVisible = isVisible
    }

    public var body: some View {
        Group {
            if isCalm || !isVisible {
                // Also the first picture of a window that macOS has not reported as visible yet; at its start the whole tube is there.
                PasteDrawing(roll: roll, form: form, isCalm: isCalm, date: roll.began)
            } else {
                TimelineView(.animation(minimumInterval: 1.0 / 60)) { moment in
                    PasteDrawing(roll: roll, form: form, isCalm: false, date: moment.date)
                }
            }
        }
        // One fixed label, not a new one for each picture.
        .accessibilityElement(children: .ignore)
        .accessibilityAddTraits(.isImage)
        .accessibilityLabel(roll.label)
    }
}

/// `PasteLines` at one moment, in the colours of the wave and with its shadow on glass.
/// Test: `PastePictureTests`
package struct PasteDrawing: View {
    let roll: PasteRoll
    let form: StandingWave.Form
    let isCalm: Bool
    let date: Date
    @Environment(\.colorScheme) private var scheme

    package init(roll: PasteRoll, form: StandingWave.Form, isCalm: Bool, date: Date) {
        self.roll = roll
        self.form = form
        self.isCalm = isCalm
        self.date = date
    }

    private var lines: [PasteLines.Line] {
        isCalm ? PasteLines.still : roll.lines(at: date)
    }

    package var body: some View {
        let overrun = PasteLines.overrun(form)
        Canvas { context, size in
            // Heights and colours are those of the band; only the canvas is wider, because its edges cut too.
            context.translateBy(x: overrun, y: 0)
            let band = CGSize(width: size.width - 2 * overrun, height: size.height)
            for line in lines { draw(line, in: context, band) }
        }
        .padding(.horizontal, -overrun)
    }

    private func draw(_ line: PasteLines.Line, in context: GraphicsContext, _ size: CGSize) {
        let ends = PasteLines.ends(of: line, in: size, form), scale = CGFloat(line.width)
        var path = Path()
        path.addLines([ends.left, ends.right])
        let paint = GraphicsContext.Shading.linearGradient(gradient, startPoint: .zero, endPoint: CGPoint(x: size.width, y: 0))
        if form == .dome {
            for width in FaceGlass.waveShadowWidths { stroke(path, .color(.black), width * scale, FaceGlass.waveShadow * line.opacity, in: context) }
        }
        stroke(path, paint, 4 * scale, 0.25 * line.opacity, in: context)
        stroke(path, paint, 2 * scale, line.opacity, in: context)
        if scheme == .dark { stroke(path, .color(.white), 0.8 * scale, StandingWave.whiteLine * line.opacity, in: context) }
    }

    private var gradient: Gradient {
        Gradient(stops: (0...8).map { (index: Int) -> Gradient.Stop in
            let place = Double(index) / 8
            let color = StandingWave.levelColor(at: StandingWave.distance(at: place)) * (scheme == .dark ? 1 : StandingWave.onLight)
            return Gradient.Stop(color: Color(red: color.x, green: color.y, blue: color.z), location: place)
        })
    }

    private func stroke(_ path: Path, _ paint: GraphicsContext.Shading, _ width: CGFloat, _ opacity: Double,
                        in context: GraphicsContext) {
        var layer = context
        layer.opacity = opacity
        layer.stroke(path, with: paint, style: StrokeStyle(lineWidth: width, lineCap: .round))
    }
}
