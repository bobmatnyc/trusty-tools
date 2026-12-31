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
                .allowsHitTesting(false)
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(spoken)
                .accessibilityAddTraits(.isStaticText)
                .accessibilitySortPriority(-1)
        }
    }
}
