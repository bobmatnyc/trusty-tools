import SwiftUI
import VoiceMacCore

/// Why: the pictures of the tests must show the places of the real window.
/// What: the frame of Full. The wave has the whole width of the window, the controls stand below it, then the list of the modes beside the
/// messages and the page. The version stands in the lower left corner of the window itself, so no page can push it away. `messages`
/// gets the height of the window. Nothing here has a height that depends on a recording.
/// Test: `FullPictureTests`, `FullLayoutTests`
package struct FullFrame<Wave: View, Controls: View, Messages: View, Page: View>: View {
    let version: AppVersion
    let section: FullSection
    let choose: @MainActor (FullSection) -> Void
    let wave: Wave
    let controls: Controls
    let messages: (CGFloat) -> Messages
    let page: Page

    package init(version: AppVersion, section: FullSection, choose: @escaping @MainActor (FullSection) -> Void,
                 @ViewBuilder wave: () -> Wave, @ViewBuilder controls: () -> Controls, @ViewBuilder messages: @escaping (CGFloat) -> Messages,
                 @ViewBuilder page: () -> Page) {
        self.version = version
        self.section = section
        self.choose = choose
        self.wave = wave()
        self.controls = controls()
        self.messages = messages
        self.page = page()
    }

    package var body: some View {
        GeometryReader { window in
            VStack(alignment: .leading, spacing: 0) {
                wave
                    .frame(maxWidth: .infinity)
                    .frame(height: FullLayout.waveHeight)
                    .padding(.horizontal, FullLayout.waveEdge)
                    .padding(.vertical, FullLayout.gap)
                controls
                    .frame(height: FullLayout.controlsHeight)
                    .padding(.horizontal, FullLayout.edge)
                    .padding(.bottom, FullLayout.bottom)
                Divider()
                HStack(spacing: 0) {
                    ModeList(section: section, choose: choose)
                    Divider()
                    VStack(alignment: .leading, spacing: 0) {
                        messages(window.size.height)
                        page.frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                    }
                }
            }
        }
        .overlay(alignment: .bottomLeading) { WindowVersion(version) }
    }
}
