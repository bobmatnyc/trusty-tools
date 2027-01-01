import SwiftUI

struct DictationView: View {
    @Bindable var model: DictationModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                TextField("Dictated text", text: $model.text, prompt: Text("Tap Start and speak."), axis: .vertical)
                    .lineLimit(6...)
                    .textFieldStyle(.roundedBorder)
                    .disabled(!model.canEdit)
                    .accessibilityHint(model.canEdit ? "Editable" : "Editable after you stop")
                if !model.canEdit {
                    Text(model.isListening ? "Listening. You can edit the text after you stop." : "Speak when “Listening” shows here.")
                        .font(.footnote)
                }
                ViewThatFits {
                    HStack { actions }
                    VStack(alignment: .leading) { actions }
                }
                .buttonStyle(.bordered)
                .disabled(model.text.isEmpty || !model.canEdit)
            }
            .padding()
        }
        .safeAreaInset(edge: .bottom) {
            MicrophoneButton(state: model.microphone.state, startTitle: "Start dictation",
                             start: model.start, stop: { await model.stop() })
                .padding()
        }
    }

    @ViewBuilder private var actions: some View {
        Button("Copy", systemImage: "doc.on.doc") { UIPasteboard.general.string = model.text }
        ShareLink(item: model.text) { Label("Share", systemImage: "square.and.arrow.up") }
        Button("Clear", systemImage: "trash", role: .destructive) { model.text = "" }
    }
}
