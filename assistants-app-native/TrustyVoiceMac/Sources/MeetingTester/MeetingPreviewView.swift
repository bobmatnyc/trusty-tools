import SwiftUI

/// Why: the user reads along while the meeting is recorded, and must not take this text for the transcript.
/// What: the settled words, below them the open ones in grey italics, each with its track, and at most one line about a
/// failure. A button hides the words and shows them again. It follows its end. VoiceOver reads the
/// words only when the user goes there; only the failure is announced.
/// Test: its rules in `MeetingPreviewTests`; the look, the scrolling and VoiceOver by hand on a Mac.
struct MeetingPreviewView: View {
    let preview: MeetingPreview
    @State private var scroll = PreviewScroll()
    @State private var position = ScrollPosition(edge: .bottom)

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("Preview").font(.headline).accessibilityAddTraits(.isHeader)
                Text(preview.isHidden ? "Hidden. The recording goes on." : "Not saved. The text is made after you stop.")
                    .font(.callout).foregroundStyle(.secondary)
                Spacer()
                if !scroll.follows, !preview.isHidden { Button("Go to the End") { goToTheEnd() } }
                // One button for both, so that the focus of the keyboard and of VoiceOver stays on it.
                Button(preview.hideTitle) {
                    preview.hideOrShow()
                    if !preview.isHidden { goToTheEnd() }
                }
            }
            if preview.hasStopped {
                Text(MeetingPreview.failureLine).foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true)
            } else if !preview.isHidden, preview.lines.isEmpty, preview.rests.isEmpty {
                Text("Words appear a few seconds after someone speaks. The first time can take longer.")
                    .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            if !preview.isHidden { words }
        }
        .onChange(of: preview.hasStopped) { _, hasStopped in
            if hasStopped { AccessibilityNotification.Announcement(MeetingPreview.failureLine).post() }
        }
    }

    private var words: some View {
        ScrollView {
            // Only the rows in view are made: three hours have thousands.
            LazyVStack(alignment: .leading, spacing: 8) {
                ForEach(preview.shownLines) { row($0.track, Text($0.segment.text)) }
                ForEach(preview.shownRests) { rest in
                    row(rest.track, Text(rest.text).italic().foregroundStyle(.secondary))
                        .accessibilityElement(children: .combine)
                        .accessibilityHint("Not final")
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .scrollPosition($position)
        .onScrollGeometryChange(for: PreviewScroll.Place.self) {
            PreviewScroll.Place(offset: $0.contentOffset.y, height: $0.containerSize.height, content: $0.contentSize.height)
        } action: { old, new in scroll.moved(from: old, to: new) }
        .onChange(of: preview.lines.count) { follow() }
        .onChange(of: preview.rests) { follow() }
    }

    private func row(_ track: MeetingTrack, _ words: Text) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            if preview.hasLabels {
                Text(track.label).font(.callout.weight(.semibold)).foregroundStyle(.secondary).frame(width: 52, alignment: .leading)
            }
            words.frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func goToTheEnd() {
        scroll.follows = true
        position.scrollTo(edge: .bottom)
    }

    private func follow() { if scroll.follows { position.scrollTo(edge: .bottom) } }
}

extension MeetingTrack {
    var label: String { self == .me ? "You" : "Others" }
}

/// Why: the text follows its end, but it must not run away from a user who reads further up.
/// What: a move up ends the following, and it goes on when the end is in view again. New words move nothing up.
/// Test: `theTextFollowsItsEndUntilTheUserScrollsUp`
struct PreviewScroll: Equatable {
    struct Place: Equatable { var offset, height, content: Double }

    var follows = true

    mutating func moved(from old: Place, to new: Place) {
        // The last line may be half visible.
        if new.offset + new.height >= new.content - 40 { follows = true } else if new.offset < old.offset - 1 { follows = false }
    }
}
