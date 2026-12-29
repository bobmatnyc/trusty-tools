import SwiftUI
import VoiceMacCore

/// The circle, or its lower half with round corners, and all between.
package struct FaceShape: Shape {
    /// 0 is folded, 1 is the whole circle.
    package var openness: Double
    package init(openness: Double) { self.openness = openness }
    package var animatableData: Double {
        get { openness }
        set { openness = newValue }
    }

    package func path(in rect: CGRect) -> Path {
        let radius = min(rect.width, rect.height) / 2, part = min(max(openness, 0), 1)
        guard part < 0.999 else { return Path(ellipseIn: rect) }
        func point(_ angle: Double) -> CGPoint { CGPoint(x: rect.midX + cos(angle) * radius, y: rect.midY + sin(angle) * radius) }
        // Where the upper edge meets the circle at the right; angles go down from there.
        let edge = -asin(part), right = point(edge), left = point(.pi - edge)
        let bend = 0.16 * (1 - part), start = edge + bend, end = .pi - edge - bend
        let inset = min(22, (right.x - left.x) / 2)
        var path = Path()
        path.addLines((0...120).map { point(start + (end - start) * Double($0) / 120) })
        path.addQuadCurve(to: CGPoint(x: left.x + inset, y: left.y), control: left)
        path.addLine(to: CGPoint(x: right.x - inset, y: right.y))
        path.addQuadCurve(to: point(start), control: right)
        path.closeSubpath()
        return path
    }
}

/// Why: the whole face is one piece of Liquid Glass, and the desktop shows through it.
/// What: the glass of macOS and `FaceFilm` on it. Words, symbols and the wave bring their own shadow.
/// Test: by hand on a Mac; its numbers in `FaceGlassTests`.
package struct FaceGround: View {
    let isRecording: Bool
    let isOpen: Bool
    let clearness: Double
    var scale: CGFloat = 1
    @Environment(\.accessibilityReduceTransparency) private var isSolid

    package init(isRecording: Bool, isOpen: Bool, clearness: Double, scale: CGFloat = 1) {
        self.isRecording = isRecording
        self.isOpen = isOpen
        self.clearness = clearness
        self.scale = scale
    }

    package var body: some View {
        ZStack {
            if !isSolid { Color.clear.glassEffect(.regular, in: FaceShape(openness: isOpen ? 1 : 0)) }
            FaceFilm(isRecording: isRecording, isOpen: isOpen, clearness: clearness, scale: scale)
        }
    }
}

/// Why: a file cannot hold the glass, so the pictures of the tests show only this.
/// What: a dark film as clear as the user wants it, and a thin bright edge. With Increase Contrast the film is strong and
/// the edge white; with Reduce Transparency the face is solid. `FaceGlass.film` decides.
/// Test: `FaceClearnessTests`, `FacePictureTests`
package struct FaceFilm: View {
    let isRecording: Bool
    let isOpen: Bool
    let clearness: Double
    /// Below 1 for a small picture of the face.
    var scale: CGFloat = 1
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.accessibilityReduceTransparency) private var isSolid

    package init(isRecording: Bool, isOpen: Bool, clearness: Double, scale: CGFloat = 1) {
        self.isRecording = isRecording
        self.isOpen = isOpen
        self.clearness = clearness
        self.scale = scale
    }

    package var body: some View {
        let shape = FaceShape(openness: isOpen ? 1 : 0), hasMoreContrast = contrast == .increased
        ZStack {
            if let film = FaceGlass.film(clearness, isSolid: isSolid, hasMoreContrast: hasMoreContrast) {
                shape.fill(.black.opacity(film))
            } else {
                shape.fill(Color(white: 0.06))
            }
            // Inside the shape, because the window ends at its edge.
            shape.stroke(edge(hasMoreContrast), lineWidth: 2 * scale * edgeWidth(hasMoreContrast)).clipShape(shape)
        }
    }

    private func edgeWidth(_ hasMoreContrast: Bool) -> CGFloat {
        if isRecording { return FaceLayout.recordingEdge }
        return hasMoreContrast ? 2 : 1
    }

    private func edge(_ hasMoreContrast: Bool) -> AnyShapeStyle {
        if isRecording { return AnyShapeStyle(Color.red) }
        if hasMoreContrast { return AnyShapeStyle(Color.white) }
        return AnyShapeStyle(LinearGradient(colors: [.white.opacity(0.75), .white.opacity(0.15), .white.opacity(0.45)],
                                            startPoint: .topLeading, endPoint: .bottomTrailing))
    }
}
