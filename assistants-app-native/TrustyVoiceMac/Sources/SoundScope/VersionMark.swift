import SwiftUI
import VoiceMacCore

/// Why: the user sees on Mini which build runs.
/// What: small numerals on a dark plate, because the soft shadow of the other words is too weak under strokes this thin. The colours
/// are fixed, so an inactive window and light mode change nothing. Clicks and drags go to the face below. VoiceOver reads it last.
/// Its place is `FaceLayout.version`.
/// Test: `AppVersionTests`, `VersionPictureTests`, `FaceGlassTests`
package struct VersionMark: View {
    let version: AppVersion

    package init(_ version: AppVersion) { self.version = version }

    package var body: some View {
        if let short = version.short, let spoken = version.spoken {
            Text(verbatim: short)
                .font(.system(size: FaceLayout.versionSize, weight: .semibold).monospacedDigit())
                .foregroundStyle(Color(white: FaceGlass.wordLight))
                .fixedSize()
                .padding(.horizontal, FaceLayout.versionPadding)
                .frame(height: FaceLayout.version.height)
                .background(.black.opacity(FaceGlass.versionPlate), in: .capsule)
                .readAsVersion(spoken)
        }
    }
}

/// Why: the user sees in Full too which build runs.
/// What: the same words as on Mini, in the quiet colour of the list and without a plate. That colour does not depend on an active window
/// and gets stronger with Increase Contrast. Its place is `FullLayout.version`; `FullFrame` puts it into the corner.
/// Test: `FullPictureTests`, `AppVersionTests`, `everyLabelHasEnoughContrast`
struct WindowVersion: View {
    let version: AppVersion
    @Environment(\.colorScheme) private var scheme
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.sidebarRowSize) private var rowSize
    @Environment(\.dynamicTypeSize) private var textSize

    init(_ version: AppVersion) { self.version = version }

    var body: some View {
        if let short = version.short, let spoken = version.spoken {
            let text = ModeText.points(rowSize, textSize), place = FullLayout.version(window: 0, text: text)
            Text(verbatim: short)
                .font(.system(size: FullLayout.smallText(text: text)).monospacedDigit())
                .foregroundStyle(Color(ModeColors.of(scheme, hasMoreContrast: contrast == .increased).quiet))
                .fixedSize()
                // Below the heading of the list.
                .padding(.leading, 10)
                .frame(width: place.width, height: place.height, alignment: .leading)
                .padding([.leading, .bottom], FullLayout.listEdge)
                .readAsVersion(spoken)
        }
    }
}

private extension View {
    /// It takes no click, and VoiceOver reads it once and last.
    func readAsVersion(_ spoken: String) -> some View {
        allowsHitTesting(false)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(spoken)
            .accessibilityAddTraits(.isStaticText)
            .accessibilitySortPriority(-1)
    }
}
