import SwiftUI

/// Why each run of the microphone ended and why the audio route changed, the newest first.
struct AudioLogView: View {
    let log: AudioLog

    var body: some View {
        List {
            Text("Since the app was opened. It holds no spoken words. Names of devices are only on this screen, not in what you share.").font(.footnote)
            ForEach(log.entries.reversed()) { entry in
                VStack(alignment: .leading) {
                    Text(entry.line).font(.footnote.monospaced()).textSelection(.enabled)
                    if let names = entry.names { Text(names).font(.footnote) }
                }
            }
        }
        .navigationTitle("Audio log")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { ShareLink(item: log.text).disabled(log.entries.isEmpty) }
    }
}
