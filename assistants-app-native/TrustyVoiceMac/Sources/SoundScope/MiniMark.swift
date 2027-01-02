import SwiftUI
import VoiceMacCore

/// The outline of the folded Mini in any size, with its own round corners. `rect` is half as high as wide.
/// Test: `theMiniButtonHasTheShapeOfMini`
package struct MiniOutline: Shape {
    package init() {}

    package func path(in rect: CGRect) -> Path {
        // Drawn in its real size, because the corners of `FaceShape` do not get smaller with it.
        let size = FacePlace.diameter, scale = rect.width / size
        return FaceShape(openness: 0).path(in: CGRect(x: 0, y: 0, width: size, height: size))
            .applying(CGAffineTransform(a: scale, b: 0, c: 0, d: scale, tx: rect.minX, ty: rect.minY - rect.width / 2))
    }
}

/// Why: the button to Mini must look like the Mini.
/// What: the folded face with the microphone, solid, so that it is clear on a light and a dark toolbar. A recording gives it a thick red
/// edge as in Mini, and a point at its corner, so the state does not depend on colour.
/// Test: `FullPictureTests`
package struct MiniMark: View {
    package static let size = CGSize(width: 48, height: 24)
    let isRecording: Bool
    @Environment(\.colorSchemeContrast) private var contrast

    package init(isRecording: Bool) { self.isRecording = isRecording }

    package var body: some View {
        let outline = MiniOutline(), rim: Color = isRecording ? .red : Color(white: contrast == .increased ? 1 : 0.6)
        ZStack {
            outline.fill(Color(white: HeldColors.plate(hasMoreContrast: contrast == .increased)))
            outline.stroke(rim, lineWidth: isRecording ? 5 : 2).clipShape(outline)
            Image(systemName: "mic.fill")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.white)
                .offset(y: -1.5)
        }
        .frame(width: Self.size.width, height: Self.size.height)
        .overlay(alignment: .topTrailing) {
            if isRecording {
                Circle().fill(.red).strokeBorder(.white, lineWidth: 1.5).frame(width: 11, height: 11).offset(x: 1.5, y: -2.5)
            }
        }
    }
}
