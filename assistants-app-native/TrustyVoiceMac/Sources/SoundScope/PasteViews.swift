import SwiftUI
import VoiceMacCore

/// Why: a paste is seen in the place of the wave.
/// What: the rising lines, at most 60 pictures a second and only in a window that can be seen. With Reduce Motion the lines
/// stand still, with the word "Pasting". The view is there only while the paste runs and its last lines rise out.
/// Test: by hand on a Mac, and `PastePictureTests`; the lines are tested in `PasteBandTests`.
public struct PasteBand: View {
    private let roll: PasteRoll
    private let form: StandingWave.Form
    @Environment(\.accessibilityReduceMotion) private var isCalm
    @State private var isVisible = true

    public init(roll: PasteRoll, form: StandingWave.Form) {
        self.roll = roll
        self.form = form
    }

    public var body: some View {
        Group {
            if isCalm || !isVisible {
                PasteDrawing(roll: roll, form: form, isCalm: isCalm, date: roll.began)
            } else {
                TimelineView(.animation(minimumInterval: 1.0 / 60)) { moment in
                    PasteDrawing(roll: roll, form: form, isCalm: false, date: moment.date)
                }
            }
        }
        .background(WindowWatcher { isVisible = $0 })
        // One fixed label, not a new one for each picture.
        .accessibilityElement(children: .ignore)
        .accessibilityAddTraits(.isImage)
        .accessibilityLabel(roll.ended == nil ? "Pasting" : "Not recording.")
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
        isCalm ? PasteLines.still : PasteLines.lines(at: date.timeIntervalSince(roll.began), endedAt: roll.ended?.timeIntervalSince(roll.began))
    }

    package var body: some View {
        ZStack {
            Canvas { context, size in
                for line in lines { draw(line, in: context, size) }
            }
            if isCalm {
                Text("Pasting").font(.caption.weight(.semibold)).foregroundStyle(scheme == .dark ? Color.white : Color.primary)
            }
        }
    }

    private func draw(_ line: PasteLines.Line, in context: GraphicsContext, _ size: CGSize) {
        // Half the widest stroke of the wave.
        let margin: CGFloat = 4, side = CGFloat(StandingWave.sideMargin(form))
        let y = margin + (size.height - 2 * margin) * CGFloat(1 - line.height)
        var path = Path()
        path.addLines([CGPoint(x: side, y: y), CGPoint(x: size.width - side, y: y)])
        let paint = GraphicsContext.Shading.linearGradient(gradient, startPoint: .zero, endPoint: CGPoint(x: size.width, y: 0))
        if form == .dome {
            for width in FaceGlass.waveShadowWidths { stroke(path, .color(.black), width, FaceGlass.waveShadow * line.opacity, in: context) }
        }
        stroke(path, paint, 4, 0.25 * line.opacity, in: context)
        stroke(path, paint, 2, line.opacity, in: context)
        if scheme == .dark { stroke(path, .color(.white), 0.8, StandingWave.whiteLine * line.opacity, in: context) }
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
