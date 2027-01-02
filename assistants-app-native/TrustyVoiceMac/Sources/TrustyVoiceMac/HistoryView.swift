import SwiftUI
import VoiceMacCore

/// Why: the user finds an earlier text and copies it, without leaving their text field.
/// What: the list, in the pane or in Full. The pane does not take the keyboard for it.
/// Test: by hand on a Mac; its rules in `HistoryTests`.
struct HistoryView: View {
    let app: DictationController
    /// Nil: all the room there is.
    let height: CGFloat?

    var body: some View {
        if app.history.entries.isEmpty {
            Text("No transcriptions since the app started.").font(.callout).foregroundStyle(.secondary)
        } else {
            if let line = app.quitLine {
                Text(line).font(.callout).foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true)
            }
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 8) {
                    ForEach(app.history.entries) { row($0) }
                }
            }
            .frame(height: height)
            HStack {
                Text("Kept until you quit.").font(.caption).foregroundStyle(.secondary)
                Spacer()
                Button("Clear All") { app.clearHistory() }
                    .accessibilityLabel("Clear all past transcriptions")
            }
        }
    }

    private func row(_ entry: PastText) -> some View {
        let time = entry.date.formatted(date: .omitted, time: .shortened)
        return HStack(alignment: .top, spacing: 8) {
            Text(time).font(.caption).monospacedDigit().foregroundStyle(.secondary).frame(width: 58, alignment: .leading)
            VStack(alignment: .leading, spacing: 2) {
                Text(entry.shown).font(.callout).lineLimit(4)
                if let kept = entry.kept {
                    Label(kept == .unconfirmed ? "May not have arrived" : "Not inserted",
                          systemImage: entry.isWaiting ? "circle.fill" : "circle")
                        .font(.caption).foregroundStyle(entry.isWaiting ? Color.orange : Color.secondary)
                        .accessibilityLabel((kept == .unconfirmed ? "May not have arrived" : "Not inserted")
                                            + (entry.isWaiting ? ", not copied yet" : ""))
                }
                Text(entry.detail).font(.caption).monospacedDigit().foregroundStyle(.secondary)
                    .help("Engine, and the time from Stop to the text")
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            Button(app.copiedID == entry.id ? "Copied" : "Copy") { app.copyPastText(entry.id) }
                .accessibilityLabel(app.copiedID == entry.id ? "Copied transcription from \(time)"
                                                            : "Copy transcription from \(time)")
            Button { app.removePastText(entry.id) } label: { Image(systemName: "xmark").frame(width: 24, height: 24).contentShape(.rect) }
                .buttonStyle(.plain)
                .help("Remove from the list")
                .accessibilityLabel("Remove transcription from \(time)")
        }
        .controlSize(.small)
    }
}
