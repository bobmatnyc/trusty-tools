import SwiftUI

struct ReplyFeedback: View {
    let store: ChatStore
    let key: ThreadKey
    let turn: String
    let current: ReplyRating?
    @State private var sending = false
    @State private var notice: String?
    @State private var failed = false
    #if os(iOS)
    private let size: CGFloat = 44
    #else
    private let size: CGFloat = 24
    #endif

    var body: some View {
        HStack(spacing: 0) {
            ForEach(ReplyRating.allCases, id: \.self) { choice in
                let selected = current == choice
                let symbol = choice == .up ? "hand.thumbsup" : "hand.thumbsdown"
                let title = choice == .up ? "Helpful" : "Not helpful"
                Button {
                    guard !sending else { return }
                    sending = true
                    notice = nil
                    let rating = choice.toggled(from: current)
                    Task {
                        defer { sending = false }
                        do {
                            try await store.rate(key, turn: turn, rating: rating)
                            failed = false
                            notice = rating == nil ? "Removed" : "Thanks!"
                        } catch {
                            failed = true
                            notice = "Couldn’t save. Try again."
                        }
                    }
                } label: {
                    Image(systemName: symbol + (selected ? ".fill" : ""))
                        .foregroundStyle(selected ? Foundry.accent : Foundry.secondary)
                        .frame(width: size, height: size).contentShape(Rectangle())
                }
                .disabled(sending)
                .accessibilityLabel(title)
                .accessibilityValue(selected ? "Selected" : "Not selected")
                .help(selected ? "Remove feedback" : "\(title) · Tell \(AssistantName.display(key.assistant))") // #14907
            }
            if let notice {
                Text(notice).font(.caption).fixedSize(horizontal: false, vertical: true)
                    .task(id: notice) {
                        guard !failed else { return }
                        try? await Task.sleep(for: .seconds(2))
                        if !Task.isCancelled { self.notice = nil }
                    }
            }
        }
    }
}
