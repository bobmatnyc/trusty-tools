import SwiftUI
import VoiceMacCore

/// Why: the user finds an earlier text and copies it, without leaving their text field.
/// What: the list, in the pane or in Full. The pane does not take the keyboard for it.
/// Test: physical, checks 13 to 15 of the checks page; its rules in `HistoryTests`.
struct HistoryView: View {
    let app: DictationController
    /// Nil: all the room there is.
    let height: CGFloat?

    var body: some View {
        if app.history.entries.isEmpty {
            Text("No transcriptions since the app started.").font(.callout).foregroundStyle(.secondary)
        } else {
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
                Text(entry.text).font(.callout).lineLimit(4)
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
