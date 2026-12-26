import SwiftUI

struct TranscriptLayout: Equatable {
    var top: CGFloat = 0
    var height: CGFloat = 0
    var viewport: CGFloat = 0

    var railHeight: CGFloat {
        let travel = height - viewport
        guard viewport > 0, travel >= viewport else { return 0 }
        return min(viewport / 2, travel / 8)
    }

    var visibleFraction: ClosedRange<CGFloat>? {
        guard railHeight > 0 else { return nil }
        let offset = min(max(-top, 0), height - viewport)
        return (offset / height)...min(1, (offset + viewport) / height)
    }

    var atBottom: Bool { top + height <= viewport + 4 }

    func resized(from old: Self) -> Bool { height != old.height || viewport != old.viewport }

    /// A move toward older rows while nothing changed its size: a scroll, by whatever means. A taller reply moves its
    /// bottom instead, and a keyboard changes the viewport.
    /// Test: `TranscriptScrollTests.testOnlyAMoveUpWithoutAResizeIsAScrollBack`.
    func scrolledBack(from old: Self) -> Bool { top > old.top + 0.25 && !resized(from: old) }
}

private struct TranscriptTicks: View {
    let layout: TranscriptLayout
    @Environment(\.colorSchemeContrast) private var contrast

    var body: some View {
        Canvas { context, size in
            guard let visible = layout.visibleFraction, size.height >= 20 else { return }
            let intervals = max(1, Int((size.height - 2) / 10))
            let last = CGFloat(intervals)
            let firstActive = Int((visible.lowerBound * last).rounded())
            let lastActive = Int((visible.upperBound * last).rounded())
            for tick in 0...intervals {
                let active = (firstActive...lastActive).contains(tick)
                let y = 1 + CGFloat(tick) / last * (size.height - 2)
                let mark = CGRect(x: 0, y: y - 0.75, width: active ? 6 : 4, height: 1.5)
                context.fill(Path(roundedRect: mark, cornerRadius: 0.75),
                             with: .color(Foundry.secondary.opacity(active ? 1 : (contrast == .increased ? 0.55 : 0.32))))
            }
        }
        .frame(width: 6, height: layout.railHeight)
        .padding(.leading, 3)
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }
}

struct TranscriptFollow {
    private(set) var following = true
    private var previous: TranscriptLayout?

    mutating func update(_ layout: TranscriptLayout) -> Bool {
        guard layout.viewport > 0, layout.height > 0 else { return false }
        defer { previous = layout }
        guard let previous else { return following && !layout.atBottom }
        let resized = layout.resized(from: previous)
        if layout.atBottom {
            following = true
        } else if layout.scrolledBack(from: previous) {
            following = false
        }
        return resized && following && !layout.atBottom
    }

    mutating func resume() { following = true }

    /// #14098: a send (a new turn start) brings the view back to the latest row; the end of a turn does not.
    /// Test: `TranscriptScrollTests.testASendResumesFollowingAndTheTurnEndDoesNot`.
    static func resumesOnSend(from old: ContinuousClock.Instant?, to new: ContinuousClock.Instant?) -> Bool {
        new != nil && new != old
    }
}

struct TranscriptScroll<Content: View>: View {
    /// #14098: a new value (a send) resumes following, so the live row is in view.
    var resumeOn: ContinuousClock.Instant? = nil
    @State private var layout = TranscriptLayout()
    @State private var follow = TranscriptFollow()
    @Namespace private var coordinateSpace
    @Namespace private var end
    @ViewBuilder let content: () -> Content

    var body: some View {
        GeometryReader { viewport in
            let viewportHeight = viewport.size.height
            let space = coordinateSpace
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(spacing: 0) {
                        content()
                        Color.clear.frame(height: 1).id(end)
                    }
                    .onGeometryChange(for: TranscriptLayout.self) { geometry in
                        TranscriptLayout(top: geometry.frame(in: .named(space)).minY,
                                         height: geometry.size.height, viewport: viewportHeight)
                    } action: { layout in
                        self.layout = layout
                        if follow.update(layout) { proxy.scrollTo(end, anchor: .bottom) }
                    }
                }
                .scrollIndicators(.hidden, axes: .vertical)
                .coordinateSpace(name: coordinateSpace)
                .onChange(of: resumeOn) { old, new in
                    if TranscriptFollow.resumesOnSend(from: old, to: new) {
                        follow.resume()
                        proxy.scrollTo(end, anchor: .bottom)
                    }
                }
                .overlay(alignment: .leading) { TranscriptTicks(layout: layout) }
                .overlay(alignment: .bottom) {
                    if !follow.following {
                        Button {
                            follow.resume()
                            proxy.scrollTo(end, anchor: .bottom)
                        } label: {
                            Image(systemName: "arrow.down")
                            .font(.system(size: 17, weight: .semibold))
                            .frame(width: 44, height: 44)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .foregroundStyle(Foundry.accent)
                        .accessibilityLabel("Scroll to latest")
                        .accessibilityIdentifier("scrollToLatest")
                        .padding(.bottom, 2)
                    }
                }
            }
        }
    }
}

#if os(iOS)
/// Only a scroll can pause following. Keyboard and reply layout changes
/// also move the viewport, but should keep the latest message in view.
/// #14212: a scroll without a finger (a tap on the status bar, VoiceOver, a keyboard) has no user phase; while it left
/// following on, the next change of size, as behind the settings, threw the reader back to the end.
struct PhoneTranscriptScroll<Content: View>: View {
    let composerActivity: Int
    @ViewBuilder let content: () -> Content
    @State private var layout = TranscriptLayout()
    @State private var position = ScrollPosition(edge: .bottom)
    @State private var following = true
    @State private var userScrolling = false
    @State private var atBottom = true

    var body: some View {
        ScrollView {
            content()
        }
        .scrollIndicators(.hidden, axes: .vertical)
        .overlay(alignment: .leading) { TranscriptTicks(layout: layout) }
        .defaultScrollAnchor(.bottom, for: .initialOffset)
        .scrollPosition($position)
        .onScrollPhaseChange { _, phase in
            userScrolling = phase == .interacting || phase == .decelerating
        }
        .onScrollGeometryChange(for: TranscriptLayout.self) { geometry in
            TranscriptLayout(top: -geometry.visibleRect.minY, height: geometry.contentSize.height,
                             viewport: geometry.visibleRect.height)
        } action: { old, new in
            layout = new
            atBottom = new.atBottom
            if new.atBottom {
                following = true
            } else if userScrolling || new.scrolledBack(from: old) {
                following = false
            } else if following && new.resized(from: old) {
                position.scrollTo(edge: .bottom)
            }
        }
        .onChange(of: composerActivity) {
            following = true
            if !atBottom { position.scrollTo(edge: .bottom) }
        }
        .overlay(alignment: .bottom) {
            if !following {
                Button {
                    following = true
                    position.scrollTo(edge: .bottom)
                } label: {
                    Image(systemName: "arrow.down")
                            .font(.system(size: 17, weight: .semibold))
                            .frame(width: 44, height: 44)
                            .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                        .foregroundStyle(Foundry.accent)
                        .accessibilityLabel("Scroll to latest")
                .accessibilityIdentifier("scrollToLatest")
                .padding(.bottom, 2)
            }
        }
    }
}
#endif
